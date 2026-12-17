use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use super::*;

#[derive(Default)]
struct MemoryRecords {
    values: RefCell<BTreeMap<String, Vec<u8>>>,
    refuse_locator: Cell<bool>,
}

impl Records for MemoryRecords {
    fn get(&self, slot: &str) -> Result<Vec<u8>, ConnectionError> {
        self.values
            .borrow()
            .get(slot)
            .cloned()
            .ok_or(ConnectionError::MissingKey)
    }
    fn put(&self, slot: &str, value: &[u8]) -> Result<(), ConnectionError> {
        if self.refuse_locator.get() && slot.starts_with("target-") {
            return Err(ConnectionError::Keyring);
        }
        self.values.borrow_mut().insert(slot.into(), value.to_vec());
        Ok(())
    }
    fn remove(&self, slot: &str) -> Result<(), ConnectionError> {
        self.values.borrow_mut().remove(slot);
        Ok(())
    }
}

fn relay(address: &str, model: &str) -> ModelChoice {
    ModelChoice {
        preset: "relay".into(),
        address: Some(address.into()),
        model: model.into(),
    }
}

#[tokio::test]
async fn actual_model_verification_is_not_publication_until_explicit_save() {
    use wiremock::matchers::{body_partial_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let server = MockServer::start().await;
    let home = tempfile::tempdir().unwrap();
    let records = MemoryRecords::default();
    let setup = Arc::new(ModelSetup::open_with(home.path(), &records).unwrap());
    let address = server.uri().replacen("http:", "https:", 1);
    let (mut profile, key) = setup
        .resolve(
            "relay",
            Some(&address),
            Some("sk-test-choice".into()),
            &records,
        )
        .unwrap();
    let canonical = profile.base.to_string();
    profile.base = reqwest::Url::parse(&server.uri()).unwrap();
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"data":[{"id":"demo"}]})),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST")).and(path("/v1/chat/completions"))
        .and(body_partial_json(serde_json::json!({"model":"demo","messages":[{"role":"user","content":"Reply with OK."}]})))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"choices":[{"message":{"content":"OK"},"finish_reason":"stop"}]})))
        .expect(1).with_priority(1).mount(&server).await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(422))
        .with_priority(5)
        .mount(&server)
        .await;
    let candidate = PendingChoice {
        pending: profile
            .prepare(home.path(), Some(key.expose().into()))
            .unwrap(),
        setup,
        preset: "relay".into(),
        address: Some(canonical),
    }
    .verify()
    .await
    .unwrap();
    assert_eq!(candidate.catalog().search("demo")[0].id, "demo");
    assert!(candidate.check("not-a-model", false).await.is_err());
    let checked = candidate.check("demo", false).await.unwrap();
    assert!(checked.report().items.iter().all(|item| !item.passed));
    assert!(records.values.borrow().is_empty());
    records.refuse_locator.set(true);
    assert!(matches!(
        checked.save_with(&records),
        Err(ConnectionError::Keyring)
    ));
    assert!(records.values.borrow().is_empty());
    records.refuse_locator.set(false);
    let active = checked.save_with(&records).unwrap();
    assert!(!active.tools_available());
    assert!(matches!(
        checked.save_with(&records),
        Err(ConnectionError::Changed)
    ));
    assert_eq!(active.selection().model, "demo");
    let restored = ModelSetup::open_with(home.path(), &records).unwrap();
    assert!(
        matches!(restored.view(), SavedChoice::Present(choice) if choice == active.selection())
    );
}

#[tokio::test]
async fn configured_shared_provider_outlives_setup_objects_with_memory_records() {
    use wiremock::matchers::{body_partial_json, method, path};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    let server = MockServer::start().await;
    let home = tempfile::tempdir().unwrap();
    let records = MemoryRecords::default();
    let shared = {
        let setup = Arc::new(ModelSetup::open_with(home.path(), &records).unwrap());
        let (mut profile, key) = setup
            .resolve(
                "relay",
                Some(&server.uri().replacen("http:", "https:", 1)),
                Some("sk-test-key".into()),
                &records,
            )
            .unwrap();
        let canonical = profile.base.to_string();
        profile.base = reqwest::Url::parse(&server.uri()).unwrap();

        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"data":[{"id":"demo"}]})),
            )
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(body_partial_json(serde_json::json!({
                "model":"demo",
                "messages":[{"role":"user","content":"Reply with OK."}]
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "choices":[{"message":{"content":"OK"},"finish_reason":"stop"}]
            })))
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .respond_with(|request: &Request| {
                let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
                if body["stream"] == true {
                    ResponseTemplate::new(200).set_body_raw(
                        concat!(
                            "data: {\"choices\":[{\"delta\":{\"content\":\"shared\"}}]}\n\n",
                            "data: {\"choices\":[{\"delta\":{\"content\":\"-ok\"},\"finish_reason\":\"stop\"}]}\n\n",
                            "data: [DONE]\n\n"
                        ),
                        "text/event-stream",
                    )
                } else {
                    ResponseTemplate::new(200).set_body_json(serde_json::json!({
                        "choices":[{"message":{"content":"OK"},"finish_reason":"stop"}]
                    }))
                }
            })
            .with_priority(5)
            .mount(&server)
            .await;

        let candidate = PendingChoice {
            pending: profile
                .prepare(home.path(), Some(key.expose().into()))
                .unwrap(),
            setup,
            preset: "relay".into(),
            address: Some(canonical),
        }
        .verify()
        .await
        .unwrap();
        let checked = candidate.check("demo", false).await.unwrap();
        let configured = checked.save_with(&records).unwrap();
        assert!(records.values.borrow().len() >= 2);

        let provider = configured.shared_provider();
        let provider_again = configured.shared_provider();
        assert!(Arc::ptr_eq(&provider, &provider_again));
        let active_provider = configured.source.verified.connection().shared_provider();
        assert!(Arc::ptr_eq(&provider, &active_provider));
        provider
    };

    let (models, streamed) = tokio::spawn(async move {
        use futures::StreamExt;
        use thalion_core::provider::ChatRequest;
        use thalion_core::session::{Message, Part, Role};

        let models = shared.list_models().await.unwrap();
        let events = shared
            .stream(ChatRequest {
                model: "demo".into(),
                system: String::new(),
                messages: vec![Message {
                    role: Role::User,
                    parts: vec![Part::Text("background shared provider".into())],
                    interrupted: false,
                }],
                dynamic_environment: String::new(),
                tools: Vec::new(),
                max_output: 16,
                cache_key: None,
            })
            .await
            .unwrap();
        let mut events = events;
        let mut text = String::new();
        while let Some(event) = events.next().await {
            if let thalion_core::provider::StreamEvent::TextDelta(delta) = event.unwrap() {
                text.push_str(&delta);
            }
        }
        (models, text)
    })
    .await
    .unwrap();

    assert_eq!(models[0].id, "demo");
    assert_eq!(streamed, "shared-ok");
}

#[test]
fn only_the_confirmed_choice_reopens_and_a_late_writer_cannot_overwrite_it() {
    let directory = tempfile::tempdir().unwrap();
    let records = MemoryRecords::default();
    let first = ModelSetup::open_with(directory.path(), &records).unwrap();
    let competing = ModelSetup::open_with(directory.path(), &records).unwrap();
    let choice = relay("https://example.invalid/team", "manual-model");
    let key = SecretKey::new("sk-test-first");
    assert!(matches!(first.view(), SavedChoice::Missing));
    first.publish(&choice, &key, &records).unwrap();
    assert!(matches!(
        competing.publish(&choice, &SecretKey::new("sk-test-late"), &records),
        Err(ConnectionError::Changed)
    ));
    let reopened = ModelSetup::open_with(directory.path(), &records).unwrap();
    assert!(matches!(reopened.view(), SavedChoice::Present(saved) if saved == &choice));
    let reuse = reopened
        .resolve("relay", choice.address.as_deref(), None, &records)
        .unwrap();
    assert_eq!(reuse.1.expose(), key.expose());
    assert!(matches!(
        reopened.resolve(
            "relay",
            Some("https://example.invalid/other"),
            None,
            &records
        ),
        Err(ConnectionError::MissingKey)
    ));
    assert!(matches!(
        reopened.resolve("openai", None, None, &records),
        Err(ConnectionError::MissingKey)
    ));
    assert_eq!(records.values.borrow().len(), 2);
    for item in directory.path().read_dir().unwrap() {
        let path = item.unwrap().path();
        if path.is_file() {
            let bytes = std::fs::read(path).unwrap();
            for private in ["example.invalid", "manual-model", key.expose()] {
                assert!(
                    !bytes
                        .windows(private.len())
                        .any(|window| window == private.as_bytes())
                );
            }
        }
    }
}

#[test]
fn a_failed_rotation_preserves_the_old_entries_and_a_successful_one_retires_them() {
    let directory = tempfile::tempdir().unwrap();
    let records = MemoryRecords::default();
    let empty = ModelSetup::open_with(directory.path(), &records).unwrap();
    let choice = relay("https://example.invalid/", "first");
    empty
        .publish(&choice, &SecretKey::new("sk-test-old"), &records)
        .unwrap();
    let baseline = records.values.borrow().clone();
    let saved = ModelSetup::open_with(directory.path(), &records).unwrap();
    records.refuse_locator.set(true);
    let replacement = relay("https://example.invalid/", "second");
    assert!(matches!(
        saved.publish(&replacement, &SecretKey::new("sk-test-new"), &records),
        Err(ConnectionError::Keyring)
    ));
    assert_eq!(*records.values.borrow(), baseline);
    records.refuse_locator.set(false);
    saved
        .publish(&replacement, &SecretKey::new("sk-test-new"), &records)
        .unwrap();
    assert_eq!(records.values.borrow().len(), 2);
    assert!(
        baseline
            .keys()
            .all(|slot| !records.values.borrow().contains_key(slot))
    );
    let reopened = ModelSetup::open_with(directory.path(), &records).unwrap();
    assert!(matches!(reopened.view(), SavedChoice::Present(saved) if saved == &replacement));
}

#[test]
fn a_writer_losing_after_vault_io_removes_only_its_unpublished_entries() {
    struct Race<'a> {
        vault: &'a MemoryRecords,
        competitor: &'a ModelSetup,
        entered: Cell<bool>,
    }
    impl Records for Race<'_> {
        fn get(&self, slot: &str) -> Result<Vec<u8>, ConnectionError> {
            self.vault.get(slot)
        }
        fn put(&self, slot: &str, value: &[u8]) -> Result<(), ConnectionError> {
            self.vault.put(slot, value)?;
            if !self.entered.replace(true) {
                self.competitor.publish(
                    &relay("https://winner.invalid/", "winner"),
                    &SecretKey::new("sk-test-winner"),
                    self.vault,
                )?;
            }
            Ok(())
        }
        fn remove(&self, slot: &str) -> Result<(), ConnectionError> {
            self.vault.remove(slot)
        }
    }
    let directory = tempfile::tempdir().unwrap();
    let vault = MemoryRecords::default();
    let first = ModelSetup::open_with(directory.path(), &vault).unwrap();
    let other = ModelSetup::open_with(directory.path(), &vault).unwrap();
    let race = Race {
        vault: &vault,
        competitor: &other,
        entered: Cell::new(false),
    };
    assert!(matches!(
        first.publish(
            &relay("https://loser.invalid/", "loser"),
            &SecretKey::new("sk-test-other"),
            &race
        ),
        Err(ConnectionError::Changed)
    ));
    assert_eq!(vault.values.borrow().len(), 2);
    let saved = ModelSetup::open_with(directory.path(), &vault).unwrap();
    assert!(matches!(saved.view(), SavedChoice::Present(choice) if choice.model == "winner"));
}

#[test]
fn changing_a_locator_does_not_rebind_its_credential_to_a_different_destination() {
    let home = tempfile::tempdir().unwrap();
    let records = MemoryRecords::default();
    let setup = ModelSetup::open_with(home.path(), &records).unwrap();
    setup
        .publish(
            &relay("https://first.invalid/", "chat"),
            &SecretKey::new("sk-test-locator"),
            &records,
        )
        .unwrap();
    let target = records
        .values
        .borrow()
        .keys()
        .find(|slot| slot.starts_with("target-"))
        .unwrap()
        .clone();
    records
        .put(&target, b"1\0relay\0https://other.invalid/")
        .unwrap();
    let lost = ModelSetup::open_with(home.path(), &records).unwrap();
    assert!(matches!(lost.view(), SavedChoice::Unavailable));
    assert!(matches!(
        lost.resolve("relay", Some("https://other.invalid/"), None, &records),
        Err(ConnectionError::MissingKey)
    ));
}

#[test]
fn a_missing_or_unrecognized_vault_record_never_becomes_an_empty_first_run() {
    let directory = tempfile::tempdir().unwrap();
    let records = MemoryRecords::default();
    let setup = ModelSetup::open_with(directory.path(), &records).unwrap();
    setup
        .publish(
            &relay("https://example.invalid/", "model"),
            &SecretKey::new("sk-test-saved"),
            &records,
        )
        .unwrap();
    let locator = records
        .values
        .borrow()
        .keys()
        .find(|slot| slot.starts_with("target-"))
        .unwrap()
        .clone();
    let bound = records
        .values
        .borrow()
        .keys()
        .find(|slot| slot.starts_with("bound-"))
        .unwrap()
        .clone();
    let original = records.get(&locator).unwrap();
    records.put(&locator, b"2\0future\0private").unwrap();
    assert!(matches!(
        ModelSetup::open_with(directory.path(), &records),
        Err(ConnectionError::UnsupportedSelection)
    ));
    assert_eq!(records.get(&locator).unwrap(), b"2\0future\0private");
    records.put(&locator, &original).unwrap();
    records.remove(&bound).unwrap();
    let lost = ModelSetup::open_with(directory.path(), &records).unwrap();
    assert!(matches!(lost.view(), SavedChoice::Unavailable));
    assert!(matches!(
        lost.resolve("relay", Some("https://example.invalid/"), None, &records),
        Err(ConnectionError::MissingKey)
    ));
}
