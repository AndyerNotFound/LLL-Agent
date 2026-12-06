//! Deterministic idempotency keys for background task dispatch.
//!
//! A background tool returns immediately with an opaque task UID, so a retried or
//! duplicated tool call must resolve to the *same* task instead of starting a second
//! copy of the work. The key is derived from the caller identity plus the normalized
//! tool arguments; it deliberately excludes the tool call id, which changes on retry.

use crate::model::ToolCall;
use serde_json::Value;

/// Build the stable key for one background dispatch.
///
/// Format: `<tool>:<16 hex digits>`. The prefix keeps keys readable when they are
/// logged; the digest keeps them bounded and collision-resistant enough for
/// in-process deduplication.
pub fn idempotency_key(
    session_id: &str,
    parent_agent_id: &str,
    tool_name: &str,
    arguments: &Value,
) -> String {
    let canonical = canonical_json(arguments);
    let mut hasher = Fnv1a::new();
    hasher.write(session_id.as_bytes());
    hasher.write(&[0]);
    hasher.write(parent_agent_id.as_bytes());
    hasher.write(&[0]);
    hasher.write(tool_name.as_bytes());
    hasher.write(&[0]);
    hasher.write(canonical.as_bytes());
    format!("{tool_name}:{:016x}", hasher.finish())
}

/// Convenience wrapper that parses the raw call arguments first.
///
/// Unparsable arguments produce `None`: the call is going to fail with a JSON error
/// anyway, and a failed parse must never be deduplicated into a real task.
pub fn idempotency_key_for_call(
    session_id: &str,
    parent_agent_id: &str,
    call: &ToolCall,
) -> Option<String> {
    let arguments = call.parsed_arguments().ok()?;
    Some(idempotency_key(
        session_id,
        parent_agent_id,
        &call.function.name,
        &arguments,
    ))
}

/// Serialize JSON with object keys sorted at every depth so that two semantically
/// identical argument objects always hash identically.
fn canonical_json(value: &Value) -> String {
    let mut out = String::new();
    write_value(value, &mut out);
    out
}

fn write_value(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by(|left, right| left.0.cmp(right.0));
            out.push('{');
            for (index, (key, item)) in entries.into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(key.clone()).to_string());
                out.push(':');
                write_value(item, out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_value(item, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

/// FNV-1a (64 bit). Chosen because it needs no dependency and is stable across
/// platforms and Rust versions, which matters for keys that may be persisted.
struct Fnv1a(u64);

impl Fnv1a {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;

    fn new() -> Self {
        Self(Self::OFFSET_BASIS)
    }

    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 ^= u64::from(*byte);
            self.0 = self.0.wrapping_mul(Self::PRIME);
        }
    }

    fn finish(self) -> u64 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn key_is_stable_across_argument_ordering() {
        let left = json!({"b": 2, "a": {"y": 1, "x": [1, 2]}});
        let right = json!({"a": {"x": [1, 2], "y": 1}, "b": 2});
        assert_eq!(
            idempotency_key("s", "p", "run_in_background", &left),
            idempotency_key("s", "p", "run_in_background", &right)
        );
    }

    #[test]
    fn key_differs_by_session_parent_and_tool() {
        let arguments = json!({"label": "job"});
        let base = idempotency_key("s", "p", "run_in_background", &arguments);
        assert_ne!(
            base,
            idempotency_key("s2", "p", "run_in_background", &arguments)
        );
        assert_ne!(
            base,
            idempotency_key("s", "p2", "run_in_background", &arguments)
        );
        assert_ne!(base, idempotency_key("s", "p", "other_tool", &arguments));
    }

    #[test]
    fn key_differs_by_arguments() {
        assert_ne!(
            idempotency_key("s", "p", "t", &json!({"millis": 100})),
            idempotency_key("s", "p", "t", &json!({"millis": 200}))
        );
    }

    #[test]
    fn key_is_prefixed_with_the_tool_name() {
        let key = idempotency_key("s", "p", "run_in_background", &json!({}));
        assert!(key.starts_with("run_in_background:"));
        assert_eq!(key.len(), "run_in_background:".len() + 16);
    }

    #[test]
    fn unparsable_arguments_never_produce_a_key() {
        let call = ToolCall {
            id: "c1".into(),
            kind: "function".into(),
            function: crate::model::FunctionCall {
                name: "t".into(),
                arguments: "{not json".into(),
            },
        };
        assert!(idempotency_key_for_call("s", "p", &call).is_none());
    }
}
