use crate::config::AgentConfig;
use crate::model::{Message, Role, Usage};

pub struct ContextCompactor;
impl ContextCompactor {
    pub fn estimate_tokens(messages: &[Message]) -> usize {
        messages
            .iter()
            .map(|message| {
                4 + estimate_text(message.content.as_deref().unwrap_or_default())
                    + message
                        .tool_calls
                        .iter()
                        .map(|call| {
                            estimate_text(&call.function.name)
                                + estimate_text(&call.function.arguments)
                        })
                        .sum::<usize>()
                    // Native reasoning/signature blocks are replayed on later
                    // tool turns and must count toward the context budget too.
                    + message.provider_metadata.as_ref()
                        .map(|metadata| estimate_text(&metadata.to_string()))
                        .unwrap_or(0)
            })
            .sum()
    }

    pub fn compact(messages: &[Message], config: &AgentConfig) -> Vec<Message> {
        if messages.is_empty() {
            return Vec::new();
        }
        let keep_recent = config.keep_recent_messages.max(1).min(messages.len());
        let mut split = messages.len().saturating_sub(keep_recent);
        while split > 0 && split < messages.len() && messages[split].role == Role::Tool {
            split -= 1;
        }
        let mut output = Vec::new();
        let mut index = 0;
        while index < split && messages[index].role == Role::System {
            output.push(messages[index].clone());
            index += 1;
        }
        if index < split {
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
            output.push(Message::system(summary));
        }
        output.extend(messages[split..].iter().cloned());
        output
    }

    pub fn compact_if_needed(
        messages: &[Message],
        usage: Usage,
        config: &AgentConfig,
    ) -> Option<Vec<Message>> {
        let tokens = Self::estimate_tokens(messages).max(usage.prompt_tokens);
        if tokens > config.context_token_limit {
            Some(Self::compact(messages, config))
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
    #[test]
    fn native_replay_metadata_is_included_in_context_estimates() {
        let mut message = Message::assistant("short");
        let plain = ContextCompactor::estimate_tokens(&[message.clone()]);
        message.provider_metadata = Some(serde_json::json!({"signature":"x".repeat(4096)}));
        assert!(ContextCompactor::estimate_tokens(&[message]) >= plain + 1024);
    }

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
}
