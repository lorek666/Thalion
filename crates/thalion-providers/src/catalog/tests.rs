use std::future::ready;

use serde_json::Value;

use super::*;

fn model(id: &str) -> ModelInfo {
    ModelInfo {
        id: id.to_owned(),
        context_window: None,
    }
}

#[tokio::test]
async fn an_echoed_credential_cannot_be_sent_back_as_a_page_cursor() {
    let key = SecretKey::new("sk-test-private");
    let mut requests = 0;
    let result = collect_pages(MODELS_TIMEOUT, MAX_PAGES, |cursor, _| {
        requests += 1;
        assert!(cursor.is_none());
        ready(
            Page {
                models: vec![model("first")],
                next: Continuation::Cursor("cursor-sk-test-private".to_owned()),
            }
            .checked(&key),
        )
    })
    .await;
    assert!(matches!(result, Err(ProviderError::Network(_))));
    assert_eq!(requests, 1);
}

#[tokio::test]
async fn catalog_stops_on_repeated_missing_or_unusable_continuations() {
    for (token, expected) in [
        ("same", 2),
        ("", 1),
        ("a\nb", 1),
        (&"x".repeat(MAX_CURSOR_BYTES + 1), 1),
    ] {
        let mut requests = 0;
        let catalog = collect_pages(MODELS_TIMEOUT, MAX_PAGES, |_, _| {
            requests += 1;
            ready(Ok(Page {
                models: vec![model("model")],
                next: Continuation::Cursor(token.to_owned()),
            }))
        })
        .await
        .unwrap();
        assert_eq!(requests, expected);
        assert!(catalog.is_partial());
        assert_eq!(catalog.search("model"), vec![model("model")]);
    }
}

#[tokio::test]
async fn catalog_preserves_distinct_models_until_a_non_adjacent_cursor_repeats() {
    let mut seen = Vec::new();
    let catalog = collect_pages(MODELS_TIMEOUT, MAX_PAGES, |cursor, _| {
        seen.push(cursor);
        let next = ["a", "b", "a"][seen.len() - 1];
        ready(Ok(Page {
            models: vec![model("common"), model(&format!("page-{}", seen.len()))],
            next: Continuation::Cursor(next.to_owned()),
        }))
    })
    .await
    .unwrap();
    assert_eq!(seen, [None, Some("a".to_owned()), Some("b".to_owned())]);
    assert!(catalog.is_partial());
    assert_eq!(catalog.entries.len(), 4);
    assert_eq!(catalog.search("page-3"), vec![model("page-3")]);
}

#[tokio::test]
async fn catalog_never_exceeds_its_page_budget_or_claims_to_have_all_results() {
    let mut requests = 0;
    let catalog = collect_pages(MODELS_TIMEOUT, MAX_PAGES, |_, _| {
        requests += 1;
        ready(Ok(Page {
            models: vec![],
            next: Continuation::Cursor(requests.to_string()),
        }))
    })
    .await
    .unwrap();
    assert_eq!(requests, MAX_PAGES);
    assert!(catalog.is_partial());
    assert!(catalog.search("").is_empty());
}

#[tokio::test]
async fn catalog_limits_distinct_ids_not_duplicate_or_invalid_rows() {
    for extra in [false, true] {
        let mut rows = vec![model("same"); 12];
        rows.extend([
            model(""),
            model("bad\nname"),
            model(&"x".repeat(MAX_ID_BYTES + 1)),
        ]);
        rows.extend((1..MAX_MODELS).map(|index| model(&format!("id-{index}"))));
        if extra {
            rows.push(model("over-limit"));
        }
        let catalog = collect_pages(MODELS_TIMEOUT, 1, |_, _| {
            ready(Ok(Page {
                models: std::mem::take(&mut rows),
                next: Continuation::End,
            }))
        })
        .await
        .unwrap();
        assert_eq!(catalog.is_partial(), extra);
        assert_eq!(catalog.entries.len(), MAX_MODELS);
        assert!(catalog.search("over-limit").is_empty());
        assert_eq!(catalog.search(" SAME "), vec![model("same")]);
        assert_eq!(catalog.search("id-4095"), vec![model("id-4095")]);
    }
}

#[tokio::test]
async fn catalog_does_not_present_late_page_errors_as_complete_success() {
    let error = collect_pages(MODELS_TIMEOUT, MAX_PAGES, |cursor, _| {
        ready(if cursor.is_none() {
            Ok(Page {
                models: vec![model("first")],
                next: Continuation::Cursor("next".to_owned()),
            })
        } else {
            Err(ProviderError::InvalidKey)
        })
    })
    .await;
    assert!(matches!(error, Err(ProviderError::InvalidKey)));
    let mut called = false;
    let result = collect_pages(Duration::ZERO, MAX_PAGES, |_, _| {
        called = true;
        ready(Ok(Page {
            models: vec![],
            next: Continuation::End,
        }))
    })
    .await;
    assert!(!called);
    assert!(matches!(result, Err(ProviderError::Timeout)));
}

#[tokio::test]
async fn catalog_limits_actual_streamed_bytes_including_json_whitespace() {
    let mut bytes = b"[]".to_vec();
    bytes.resize(MAX_PAGE_BYTES, b' ');
    let response = |data| ProviderResponse::mock(200, "application/json", data);
    assert_eq!(
        read_page::<Value>(response(bytes.clone())).await.unwrap(),
        serde_json::json!([])
    );
    bytes.push(b' ');
    assert!(matches!(
        read_page::<Value>(response(bytes)).await,
        Err(ProviderError::Network(_))
    ));
}
