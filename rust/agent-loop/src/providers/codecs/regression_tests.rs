use super::*;
use serde_json::json;

struct EofState {
    text: String,
}
impl StreamState for EofState {
    fn handle(
        &mut self,
        frame: Frame,
        sink: &mut dyn FnMut(ModelEvent),
    ) -> Result<(), ModelFailure> {
        self.text.push_str(&frame.data);
        sink(ModelEvent::TextDelta(frame.data));
        Ok(())
    }
    fn finish(self: Box<Self>) -> Result<Reply, ModelFailure> {
        Ok(reply(Some(self.text), Vec::new(), Usage::default(), None))
    }
}

#[test]
fn final_eof_event_reaches_the_live_sink() {
    let mut decoder = StreamDecoder {
        state: Box::new(EofState {
            text: String::new(),
        }),
        framer: Framer::new(),
    };
    let mut output = String::new();
    decoder
        .push(b"data: tail", &mut |_| {
            panic!("incomplete frame dispatched early")
        })
        .unwrap();
    let result = decoder
        .finish_with_sink(&mut |event| {
            if let ModelEvent::TextDelta(text) = event {
                output.push_str(&text);
            }
        })
        .unwrap();
    assert_eq!(output, "tail");
    assert_eq!(result.message.content.as_deref(), Some("tail"));
}

#[test]
fn error_codes_and_metadata_names_are_not_credentials_safe_by_character_shape() {
    let canary = "api-key-canary-do-not-echo";
    let error = provider_error(&json!({"type":canary,"code":canary,"message":canary}));
    assert!(!error.detail.contains(canary));
    let message =
        Message::assistant("hello").with_provider_metadata(json!({(canary):{"required":true}}));
    let error = require_replayable_metadata(&message, Protocol::OpenaiChat).unwrap_err();
    assert!(!error.detail.contains(canary));
    assert_eq!(
        provider_error(&json!({"type":"rate_limit_error"})).kind,
        ModelFailureKind::RateLimit
    );
}
