use crate::config::AgentConfig;
use crate::feedback::FeedbackEvent;
use crate::model::{Message, Role, Usage};
use crate::optimization;

const FEEDBACK_SUMMARY_NAME: &str = "feedback_summary";

fn is_feedback_summary(message: &Message) -> bool {
    message.role == Role::User && message.name.as_deref() == Some(FEEDBACK_SUMMARY_NAME)
}

pub struct ContextCompactor;
impl ContextCompactor {
    pub fn estimate_tokens(messages: &[Message]) -> usize {
        messages.iter().map(Self::message_tokens).sum()
    }

    pub(crate) fn message_tokens(message: &Message) -> usize {
        4 + estimate_text(message.content.as_deref().unwrap_or_default())
            + message
                .tool_calls
                .iter()
                .map(|call| {
                    estimate_text(&call.function.name) + estimate_text(&call.function.arguments)
                })
                .sum::<usize>()
    }

    pub fn compact(messages: &[Message], config: &AgentConfig) -> Vec<Message> {
        Self::discard_history(messages, config, 0).unwrap_or_else(|| messages.to_vec())
    }

    /// Returns a replacement only if at least one committed history message was removed.
    /// `pending` protects a request's uncommitted suffix during provider-overflow retries.
    pub(crate) fn discard_history(
        messages: &[Message],
        config: &AgentConfig,
        pending: usize,
    ) -> Option<Vec<Message>> {
        let keep_recent = config
            .keep_recent_messages
            .max(1)
            .max(pending)
            .min(messages.len());
        let mut split = messages.len().saturating_sub(keep_recent);
        while split > 0 && split < messages.len() && messages[split].role == Role::Tool {
            split -= 1;
        }
        let mut output = Vec::new();
        let mut index = 0;
        while index < split
            && (messages[index].role == Role::System
                || is_feedback_summary(&messages[index])
                || optimization::is_memory(&messages[index]))
        {
            output.push(messages[index].clone());
            index += 1;
        }
        if index == split {
            return None;
        }
        {
            let old = &messages[index..split];
            let tool_calls: usize = old.iter().map(|message| message.tool_calls.len()).sum();
            let errors = old
                .iter()
                .filter(|message| {
                    message.role == Role::Tool
                        && message
                            .content
                            .as_deref()
                            .unwrap_or_default()
                            .starts_with("ERROR")
                })
                .count();
            let mut summary = format!("[History summary] {} earlier messages compacted; tool calls: {tool_calls}, errors: {errors}.\n", old.len());
            for message in old {
                if optimization::is_note(message)
                    || (config.self_optimization && optimization::is_review_result(message))
                {
                    continue;
                }
                let text = message
                    .content
                    .as_deref()
                    .unwrap_or_default()
                    .replace('\n', " ");
                let clipped: String = text.chars().take(160).collect();
                if !clipped.is_empty() {
                    summary.push_str(&format!("- {:?}: {clipped}\n", message.role));
                }
                if !message.tool_calls.is_empty() {
                    let names = message
                        .tool_calls
                        .iter()
                        .map(|call| call.function.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    summary.push_str(&format!("  tools: {names}\n"));
                }
            }
            if output.iter().chain(old).any(|message| {
                FeedbackEvent::is_message(message)
                    || is_feedback_summary(message)
                    || optimization::is_note(message)
                    || (config.self_optimization && optimization::is_review_result(message))
            }) {
                // Preserve the authority of observation excerpts across compactions.
                let mut message = Message::user(summary);
                message.name = Some(FEEDBACK_SUMMARY_NAME.into());
                output.push(message);
            } else {
                output.push(Message::system(summary));
            }
        }
        output.extend_from_slice(&messages[split..]);
        Some(output)
    }

    pub fn compact_if_needed(
        messages: &[Message],
        usage: Usage,
        config: &AgentConfig,
    ) -> Option<Vec<Message>> {
        let tokens = Self::estimate_tokens(messages).max(usage.prompt_tokens);
        if tokens > config.context_token_limit {
            Self::discard_history(messages, config, 0)
        } else {
            None
        }
    }
}

fn estimate_text(text: &str) -> usize {
    let mut ascii = 0usize;
    let mut wide = 0usize;
    for character in text.chars() {
        if character.is_ascii() {
            ascii += 1;
        } else {
            wide += 1;
        }
    }
    ascii / 4 + wide
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feedback::FeedbackSpec;

    #[test]
    fn compaction_keeps_system_prompt_and_recent_tool_pair() {
        let config = AgentConfig {
            keep_recent_messages: 2,
            ..AgentConfig::default()
        };
        let messages = vec![
            Message::system("system"),
            Message::user("old"),
            Message::assistant("tool call"),
            Message::tool("c1", "echo", "result"),
            Message::user("recent"),
        ];
        let compacted = ContextCompactor::compact(&messages, &config);
        assert_eq!(compacted[0].content.as_deref(), Some("system"));
        assert!(compacted.iter().any(|message| message
            .content
            .as_deref()
            .unwrap_or_default()
            .contains("History summary")));
        assert!(compacted
            .iter()
            .any(|message| message.tool_call_id.as_deref() == Some("c1")));
        assert_eq!(compacted.last().unwrap().content.as_deref(), Some("recent"));
    }

    #[test]
    fn compacted_observations_keep_user_role() {
        let config = AgentConfig {
            keep_recent_messages: 1,
            ..AgentConfig::default()
        };
        let observation = FeedbackEvent {
            id: 1,
            due_at: 5,
            spec: FeedbackSpec::new("s", "a", "fixture", serde_json::json!("observed-value")),
        };
        let messages = vec![
            Message::system("system"),
            Message::user("x".repeat(150)),
            observation.into_message(),
            Message::assistant("ack"),
            Message::user("recent"),
        ];
        let mut compacted = ContextCompactor::compact(&messages, &config);
        assert_eq!(compacted[0].role, Role::System);
        assert_eq!(compacted[1].role, Role::User);
        let summary = compacted[1].content.clone();
        assert!(summary
            .as_deref()
            .unwrap()
            .chars()
            .skip(160)
            .collect::<String>()
            .contains("observed-value"));

        compacted.push(Message::assistant("continued"));
        let compacted_again = ContextCompactor::compact(&compacted, &config);
        assert_eq!(compacted_again[1].role, Role::User);
        assert_eq!(compacted_again[1].content, summary);
        assert_eq!(compacted_again[2].role, Role::User);
    }
}
