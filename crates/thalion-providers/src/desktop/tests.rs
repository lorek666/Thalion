use super::*;
use crate::openai::{CredentialError, KeySource, SecretKey};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use thalion_core::provider::{CacheInputAccounting, ChatRequest, ProviderErrorKind};
use thalion_core::session::{Message, Part, Role};
use wiremock::matchers::{bearer_token, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn local_transport_profile(server: &MockServer) -> ConnectionProfile {
    let address = server.uri().replacen("http:", "https:", 1);
    let mut profile = relay(&address, "default");
    profile.base = reqwest::Url::parse(&server.uri()).unwrap();
    profile
}

#[tokio::test]
async fn shared_provider_forwards_all_protocol_behavior_and_owns_its_adapter() {
    use futures::StreamExt;

    for (preset, accounting) in [
        ("openai", CacheInputAccounting::Unknown),
        ("anthropic", CacheInputAccounting::Uncached),
        ("gemini", CacheInputAccounting::Inclusive),
    ] {
        let server = MockServer::start().await;
        let home = tempfile::tempdir().unwrap();
        let vault = MemoryVault::default();
        let mut profile = ConnectionProfile::new(preset, None, "shared-test-account").unwrap();
        profile.base = reqwest::Url::parse(&server.uri()).unwrap();
        vault
            .keys
            .borrow_mut()
            .insert(profile.slot.clone(), SecretKey::new("sk-test-key"));

        let model_body = match preset {
            "anthropic" => serde_json::json!({"data":[{"id":"demo"}],"has_more":false}),
            "gemini" => {
                serde_json::json!({"models":[{"name":"models/demo","supportedGenerationMethods":["generateContent"]}]})
            }
            _ => serde_json::json!({"data":[{"id":"demo"}]}),
        };
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(model_body))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(501))
            .mount(&server)
            .await;

        let connection = profile
            .prepare_with(home.path(), None, &vault)
            .unwrap()
            .verify()
            .await
            .unwrap()
            .activate_with(&vault)
            .unwrap();
        let shared = connection.shared_provider();
        let shared_again = connection.shared_provider();
        assert!(Arc::ptr_eq(&shared, &shared_again));
        {
            let direct = connection.provider();
            assert_eq!(shared.id(), direct.id());
            assert_eq!(shared.capabilities("demo"), direct.capabilities("demo"));
            assert_eq!(shared.cache_input_accounting(), accounting);
            assert_eq!(
                shared.cache_input_accounting(),
                direct.cache_input_accounting()
            );
            assert_eq!(shared.list_models().await, direct.list_models().await);
            assert_eq!(
                shared.self_check("demo").await,
                direct.self_check("demo").await
            );

            let request = ChatRequest {
                model: "demo".into(),
                system: String::new(),
                messages: vec![Message {
                    role: Role::User,
                    parts: vec![Part::Text("adapter forwarding".into())],
                    interrupted: false,
                }],
                dynamic_environment: String::new(),
                tools: Vec::new(),
                max_output: 8,
                cache_key: None,
            };
            let direct_stream = direct.stream(request.clone()).await;
            let shared_stream = shared.stream(request).await;
            let direct_events = match direct_stream {
                Ok(stream) => Ok(stream.collect::<Vec<_>>().await),
                Err(error) => Err(error),
            };
            let shared_events = match shared_stream {
                Ok(stream) => Ok(stream.collect::<Vec<_>>().await),
                Err(error) => Err(error),
            };
            assert_eq!(shared_events, direct_events);
        }
        drop(connection);

        let models = tokio::spawn(async move { shared.list_models().await.unwrap() })
            .await
            .unwrap();
        assert_eq!(models[0].id, "demo");
    }
}

#[tokio::test]
async fn a_model_list_containing_the_saved_credential_is_not_exposed_as_suggestions() {
    let server = MockServer::start().await;
    let home = tempfile::tempdir().unwrap();
    let profile = local_transport_profile(&server);
    let vault = MemoryVault::default();
    vault
        .keys
        .borrow_mut()
        .insert(profile.slot.clone(), SecretKey::new("sk-test-fixture"));
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data":[{"id":"model-a"},{"id":"configuration-sk-test-fixture"}]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let result = profile
        .prepare_with(home.path(), None, &vault)
        .unwrap()
        .verify()
        .await;
    assert!(matches!(
        result,
        Err(ConnectionError::Request(ProviderErrorKind::Network))
    ));
}

#[tokio::test]
async fn unsupported_features_do_not_prove_a_manual_model_can_answer_an_ordinary_chat() {
    use wiremock::matchers::body_partial_json;
    let server = MockServer::start().await;
    let home = tempfile::tempdir().unwrap();
    let vault = MemoryVault::default();
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"data":[]})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(body_partial_json(serde_json::json!({
            "model":"manual-chat","messages":[{"role":"user","content":"Reply with OK."}]
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "choices":[{"message":{"content":"OK"},"finish_reason":"stop"}]
        })))
        .with_priority(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(422))
        .with_priority(5)
        .mount(&server)
        .await;
    let connection = local_transport_profile(&server)
        .prepare_with(home.path(), Some("sk-test-chat".into()), &vault)
        .unwrap()
        .verify()
        .await
        .unwrap()
        .activate_with(&vault)
        .unwrap();
    let refused = connection.check_model("unknown-model", false).await;
    assert!(refused.is_err());
    let chat_only = connection.check_model("manual-chat", false).await.unwrap();
    assert_eq!(chat_only.items.len(), 4);
    assert!(chat_only.items.iter().all(|item| !item.passed));
}

#[tokio::test]
async fn a_model_that_only_answers_in_streams_can_be_selected_but_an_auth_failure_is_not_retried() {
    use wiremock::matchers::body_partial_json;
    let server = MockServer::start().await;
    let home = tempfile::tempdir().unwrap();
    let vault = MemoryVault::default();
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"data":[]})))
        .expect(1)
        .mount(&server)
        .await;
    let frames = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"O\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"K\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    Mock::given(method("POST"))
        .and(body_partial_json(
            serde_json::json!({"model":"stream-only","stream":true}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_raw(frames, "text/event-stream"))
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(body_partial_json(
            serde_json::json!({"model":"not-allowed"}),
        ))
        .respond_with(ResponseTemplate::new(403))
        .expect(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(422))
        .with_priority(5)
        .mount(&server)
        .await;
    let connection = local_transport_profile(&server)
        .prepare_with(home.path(), Some("sk-test-stream".into()), &vault)
        .unwrap()
        .verify()
        .await
        .unwrap()
        .activate_with(&vault)
        .unwrap();
    assert!(matches!(
        connection.check_model("not-allowed", false).await,
        Err(ConnectionError::Request(ProviderErrorKind::InvalidKey))
    ));
    let report = connection.check_model("stream-only", false).await.unwrap();
    assert!(
        report.items.iter().any(
            |item| item.passed && item.kind == thalion_core::provider::SelfCheckKind::Streaming
        )
    );
    assert!(connection.provider().capabilities("stream-only").streaming);
}

#[tokio::test]
async fn a_failed_or_abandoned_connection_never_replaces_a_working_key() {
    let home = tempfile::tempdir().unwrap();
    let server = MockServer::start().await;
    let profile = || local_transport_profile(&server);
    let vault = MemoryVault::default();
    let slot = profile().slot;
    vault
        .keys
        .borrow_mut()
        .insert(slot.clone(), SecretKey::new("sk-test-working"));
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(bearer_token("sk-test-rejected"))
        .respond_with(ResponseTemplate::new(401).set_body_string("opaque test-server detail"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(bearer_token("sk-test-replacement"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"data":[{"id":"model-a"}]})),
        )
        .expect(2)
        .mount(&server)
        .await;
    let denied = profile()
        .prepare_with(home.path(), Some("sk-test-rejected".into()), &vault)
        .unwrap()
        .verify()
        .await;
    assert!(matches!(
        denied,
        Err(ConnectionError::Request(ProviderErrorKind::InvalidKey))
    ));
    assert_eq!(vault.keys.borrow()[&slot].expose(), "sk-test-working");
    let verified = profile()
        .prepare_with(home.path(), Some("sk-test-replacement".into()), &vault)
        .unwrap()
        .verify()
        .await
        .unwrap();
    drop(verified);
    assert_eq!(vault.keys.borrow()[&slot].expose(), "sk-test-working");
    let verified = profile()
        .prepare_with(home.path(), Some("sk-test-replacement".into()), &vault)
        .unwrap()
        .verify()
        .await
        .unwrap();
    let active = verified.activate_with(&vault).unwrap();
    assert_eq!(active.catalog().search("MODEL")[0].id, "model-a");
    assert_eq!(vault.keys.borrow()[&slot].expose(), "sk-test-replacement");
}

#[tokio::test]
async fn a_reopened_profile_uses_its_own_key_without_writing_it_again() {
    let server = MockServer::start().await;
    let home = tempfile::tempdir().unwrap();
    let profile = local_transport_profile(&server);
    let vault = MemoryVault {
        reject_writes: true,
        ..Default::default()
    };
    vault
        .keys
        .borrow_mut()
        .insert(profile.slot.clone(), SecretKey::new("sk-test-saved"));
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(bearer_token("sk-test-saved"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"data":[]})))
        .expect(1)
        .mount(&server)
        .await;
    let active = profile
        .prepare_with(home.path(), None, &vault)
        .unwrap()
        .verify()
        .await
        .unwrap()
        .activate_with(&vault)
        .unwrap();
    assert!(active.catalog().search("").is_empty());
    assert!(matches!(
        active.check_model("bad\nmodel", false).await,
        Err(ConnectionError::Model)
    ));
    assert!(matches!(
        local_transport_profile(&server).prepare_with(std::path::Path::new("."), None, &vault),
        Err(ConnectionError::Storage)
    ));
    assert_eq!(vault.reads.borrow().len(), 1);
}

#[derive(Default)]
struct MemoryVault {
    keys: RefCell<HashMap<String, SecretKey>>,
    reads: RefCell<Vec<String>>,
    reject_writes: bool,
}

impl Vault for MemoryVault {
    fn read(&self, slot: &str) -> Result<SecretKey, CredentialError> {
        self.reads.borrow_mut().push(slot.to_owned());
        self.keys
            .borrow()
            .get(slot)
            .cloned()
            .ok_or(CredentialError::MissingKey)
    }

    fn write(&self, slot: &str, key: &SecretKey) -> Result<(), CredentialError> {
        if self.reject_writes {
            return Err(CredentialError::Unavailable);
        }
        self.keys.borrow_mut().insert(slot.to_owned(), key.clone());
        Ok(())
    }
}

#[test]
fn preparing_a_key_neither_reads_another_account_nor_writes_the_candidate() {
    let vault = MemoryVault::default();
    let first = relay("https://one.example", "default");
    let second = relay("https://two.example", "default");
    let bound = BoundKey::resolve(&first, Some("sk-test-first".to_owned()), &vault).unwrap();
    assert!(vault.keys.borrow().is_empty());
    assert!(vault.reads.borrow().is_empty());
    assert!(bound.load(SERVICE, &second.slot).is_err());
    assert!(bound.load("thalion", &first.slot).is_err());
    assert_eq!(
        bound.load(SERVICE, &first.slot).unwrap().expose(),
        "sk-test-first"
    );
    bound.save_if_new(&vault).unwrap();
    let saved = BoundKey::resolve(&first, None, &vault).unwrap();
    assert_eq!(
        saved.load(SERVICE, &first.slot).unwrap().expose(),
        "sk-test-first"
    );
    assert!(matches!(
        BoundKey::resolve(&second, None, &vault),
        Err(ConnectionError::MissingKey)
    ));
    assert_eq!(*vault.reads.borrow(), [first.slot, second.slot]);
}

#[test]
fn malformed_secrets_and_unavailable_secure_storage_cannot_be_reported_as_saved() {
    let vault = MemoryVault {
        reject_writes: true,
        ..Default::default()
    };
    let profile = relay("https://one.example", "default");
    for raw in ["", " space", "sk-test\nunsafe", &"x".repeat(1025)] {
        assert!(matches!(
            BoundKey::resolve(&profile, Some(raw.into()), &vault),
            Err(ConnectionError::InvalidKey)
        ));
    }
    let new = BoundKey::resolve(&profile, Some("sk-test-okay".into()), &vault).unwrap();
    assert_eq!(new.save_if_new(&vault), Err(ConnectionError::Keyring));
    assert!(vault.keys.borrow().is_empty());
    assert!(vault.reads.borrow().is_empty());
}

#[test]
fn a_credential_in_the_destination_is_rejected_before_creating_local_state() {
    let home = tempfile::tempdir().unwrap();
    let vault = MemoryVault::default();
    let profile = relay("https://relay.example/sk-test-in-path/v1", "default");
    assert!(matches!(
        profile.prepare_with(home.path(), Some("sk-test-in-path".into()), &vault),
        Err(ConnectionError::InvalidKey)
    ));
    assert_eq!(home.path().read_dir().unwrap().count(), 0);
    assert!(vault.keys.borrow().is_empty());
}

fn relay(address: &str, account: &str) -> ConnectionProfile {
    ConnectionProfile::new("relay", Some(address), account).unwrap()
}

#[test]
fn the_four_shipped_choices_default_to_a_relay_without_an_address() {
    let choices = presets().unwrap();
    assert_eq!(
        choices
            .iter()
            .map(|item| item.id.as_str())
            .collect::<Vec<_>>(),
        ["relay", "anthropic", "openai", "gemini"]
    );
    assert_eq!(
        choices.iter().filter(|item| item.custom_endpoint).count(),
        1
    );
    assert!(choices[0].custom_endpoint);
    assert_eq!(
        ConnectionProfile::new("relay", None, "default").unwrap_err(),
        ProfileError::Endpoint
    );
    for (id, expected) in [
        ("anthropic", crate::anthropic::OFFICIAL_BASE_URL),
        ("openai", "https://api.openai.com"),
        ("gemini", crate::gemini::OFFICIAL_BASE_URL),
    ] {
        let profile = ConnectionProfile::new(id, None, "default").unwrap();
        assert_eq!(profile.base.as_str().trim_end_matches('/'), expected);
        assert_eq!(
            ConnectionProfile::new(id, Some("https://custom.example"), "default").unwrap_err(),
            ProfileError::Endpoint
        );
    }
    assert_eq!(
        ConnectionProfile::new("unknown", None, "default").unwrap_err(),
        ProfileError::Preset
    );
}

#[test]
fn slots_follow_the_actual_endpoint_and_never_share_credentials_with_another_identity() {
    let original = relay("https://R.example:443/team/", "person").slot;
    assert_eq!(original, relay("https://r.example/team/v1/", "person").slot);
    for different in [
        relay("https://r.example/Team", "person"),
        relay("https://r.example/team", "other"),
        relay("https://r.example:8443/team", "person"),
        relay("https://other.example/team", "person"),
    ] {
        assert_ne!(original, different.slot);
    }
    assert_ne!(
        relay("https://api.openai.com", "default").slot,
        ConnectionProfile::new("openai", None, "default")
            .unwrap()
            .slot
    );
    assert_eq!(original.len(), 64);
    assert!(original.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let shown = format!(
        "{:?}",
        relay("https://private.example/internal", "private-account")
    );
    for private in [
        "private.example",
        "internal",
        "private-account",
        original.as_str(),
    ] {
        assert!(!shown.contains(private));
    }
}

#[test]
fn desktop_rejects_insecure_malformed_and_credential_bearing_addresses_before_accessing_a_vault() {
    for address in [
        "http://relay.example",
        "https://person@relay.example",
        "https://@relay.example",
        "https://relay.example/v1?key=sample",
        "https://relay.example/#fragment",
        " https://relay.example",
        "https://relay.\nexample",
        "https:\\relay.example",
        "file:///folder",
        "https://",
    ] {
        assert_eq!(
            ConnectionProfile::new("relay", Some(address), "default").unwrap_err(),
            ProfileError::Endpoint
        );
    }
    for account in ["", " alice", "alice ", "abc\n123", &"x".repeat(129)] {
        assert_eq!(
            ConnectionProfile::new("relay", Some("https://relay.example"), account).unwrap_err(),
            ProfileError::Account
        );
    }
}
