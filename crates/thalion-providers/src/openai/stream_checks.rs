use futures::StreamExt;
use futures::stream::BoxStream;
use thalion_core::provider::{ProviderError, StopReason, StreamEvent};

use super::{MockResponseData, ProviderResponse};

pub(crate) async fn check_utf8_frames(
    frame: String,
    decode: impl Fn(ProviderResponse) -> BoxStream<'static, Result<StreamEvent, ProviderError>>,
) {
    let offset = frame.find("泰🌱").expect("fixture needs multibyte text");
    for chunk_size in [1, 2, 3, 7, offset + 1, offset + 5] {
        let response = |body| {
            ProviderResponse::Mock(MockResponseData {
                status: 200,
                content_type: Some("text/event-stream".to_owned()),
                body,
                chunk_size,
            })
        };
        let events = decode(response(frame.as_bytes().to_vec()))
            .collect::<Vec<_>>()
            .await;
        let mut text = String::new();
        let mut finished = false;
        for event in &events {
            assert!(!finished, "event after completion: {events:?}");
            match event {
                Ok(StreamEvent::TextDelta(delta)) => text.push_str(delta),
                Ok(StreamEvent::Done(StopReason::EndTurn)) => finished = true,
                other => assert!(matches!(other, Ok(StreamEvent::Usage(_))), "{event:?}"),
            }
        }
        assert!(finished);
        assert_eq!(text, "泰🌱");

        let mut invalid = frame.as_bytes().to_vec();
        invalid[offset + 1] = 0xff;
        let truncated = frame.as_bytes()[..offset + 5].to_vec();
        for broken in [invalid, truncated] {
            let events = decode(response(broken)).collect::<Vec<_>>().await;
            assert!(
                matches!(events.last(), Some(Err(ProviderError::Network(_)))),
                "{events:?}"
            );
            assert!(
                events
                    .iter()
                    .all(|item| matches!(item, Err(_) | Ok(StreamEvent::Usage(_)))),
                "{events:?}"
            );
        }
    }
}
