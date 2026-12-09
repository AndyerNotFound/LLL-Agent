//! Context compaction driven by provider-reported usage.
//!
//! The agent keeps one local transcript and one outgoing view. Compaction never edits
//! the transcript: it installs a *prefix* (an upstream summary plus any optimizer
//! memory) and records the index where the retained tail starts. Every later request
//! therefore sends `system + prefix + transcript[tail_start..]`, while
//! [`crate::AgentLoop::messages`] keeps growing untouched.
//!
//! Three inputs decide when a prefix is replaced:
//!
//! * the `usage` the provider reported for a reply, compared with a per-model
//!   threshold from the provider document;
//! * whether that reply carried tool calls, so compaction only ever interrupts a run
//!   that is going to continue;
//! * the retention rule, which is either a message count or a token count.
//!
//! A token retention rule cuts at the boundary whose retained size is closest to the
//! target in absolute distance, and may therefore keep slightly more than asked. A
//! boundary that would separate an assistant `tool_calls` message from its tool
//! results is never used; the cut moves outward to keep the pair whole.

use crate::context_compactor::ContextCompactor;
use crate::model::{Message, Role};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Name carried by the message that stands in for compacted history.
pub const COMPACTION_SUMMARY_NAME: &str = "compaction_summary";

/// Appended to the transcript the summarization request carries.
const SUMMARY_INSTRUCTION: &str = "\
Summarize the conversation transcript above for an agent that must continue the same work.
Preserve the user's goals and constraints, decisions already made and why, file paths and
identifiers that were touched, tool calls whose results still matter, and open questions or
known failures. Drop greetings, repeated narration and superseded plans.
Answer with the summary only, at most 400 words. Do not call tools.";

/// Smallest body a summarization request is allowed to carry.
const MIN_SUMMARY_BUDGET: usize = 512;

/// How much of the transcript a compaction keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum RetainRule {
    /// Keep the newest `count` messages.
    Messages { count: usize },
    /// Keep the newest messages whose total estimate is closest to `count` tokens.
    Tokens { count: usize },
}

impl Default for RetainRule {
    fn default() -> Self {
        Self::Messages { count: 8 }
    }
}

impl RetainRule {
    /// The configured target, in messages or tokens.
    pub fn count(self) -> usize {
        match self {
            Self::Messages { count } | Self::Tokens { count } => count,
        }
    }
}

/// One model's compaction rule. An absent `retain` inherits the document default.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelCompactionRule {
    /// Prompt tokens above which a tool-calling reply triggers compaction. `0` disables
    /// compaction for this model without affecting any other entry.
    pub threshold_tokens: usize,
    #[serde(default)]
    pub retain: Option<RetainRule>,
}

/// Compaction settings carried by a provider document.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CompactionConfig {
    /// Fallback threshold for models without an entry. `0` leaves compaction off.
    pub threshold_tokens: usize,
    /// Fallback retention rule.
    pub retain: RetainRule,
    /// Overrides keyed by upstream model name, or by route name when a route pins one
    /// model. A model entry wins over a route entry.
    pub models: BTreeMap<String, ModelCompactionRule>,
}

impl CompactionConfig {
    /// Resolve the rule for one completion. `model` is the upstream model that actually
    /// answered; `route` is the configured route name, which is also what
    /// [`crate::AgentConfig::model`] holds in provider mode.
    pub fn policy_for(&self, route: Option<&str>, model: Option<&str>) -> Option<CompactionPolicy> {
        let rule = model
            .and_then(|model| self.models.get(model))
            .or_else(|| route.and_then(|route| self.models.get(route)));
        let (threshold_tokens, retain) = match rule {
            Some(rule) => (rule.threshold_tokens, rule.retain.unwrap_or(self.retain)),
            None => (self.threshold_tokens, self.retain),
        };
        (threshold_tokens > 0).then_some(CompactionPolicy {
            threshold_tokens,
            retain,
        })
    }

    /// True when any threshold is configured, so the loop must consult
    /// [`Self::policy_for`] before each step.
    pub fn is_enabled(&self) -> bool {
        self.threshold_tokens > 0 || self.models.values().any(|rule| rule.threshold_tokens > 0)
    }

    /// Offline validation. Diagnostics never echo configured values.
    pub fn validate(&self) -> Result<(), String> {
        if self.retain.count() == 0 {
            return Err("compaction retain count must be at least one".into());
        }
        if self.models.len() > 256 {
            return Err("too many per-model compaction rules".into());
        }
        for (name, rule) in &self.models {
            if name.trim().is_empty() || name.len() > 512 {
                return Err("compaction rule names must be nonempty and bounded".into());
            }
            if rule.retain.is_some_and(|retain| retain.count() == 0) {
                return Err("compaction retain count must be at least one".into());
            }
        }
        Ok(())
    }
}

/// The rule one completion resolved to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactionPolicy {
    pub threshold_tokens: usize,
    pub retain: RetainRule,
}

/// What one compaction did, for hosts and tests.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactionReport {
    pub threshold_tokens: usize,
    pub retain: RetainRule,
    /// Prompt tokens the provider reported for the reply that triggered this compaction.
    pub prompt_tokens: usize,
    /// Transcript messages replaced by the summary.
    pub summarized_messages: usize,
    /// Transcript messages the outgoing view still carries verbatim.
    pub retained_messages: usize,
    /// Estimated size of the summary message itself.
    pub summary_tokens: usize,
}

/// The installed outgoing prefix and the tail it replaces.
#[derive(Clone, Debug)]
pub(crate) struct Compaction {
    /// Index into the local transcript where the retained tail begins.
    pub(crate) tail_start: usize,
    /// Messages that stand in for `transcript[..tail_start]`.
    pub(crate) prefix: Vec<Message>,
    pub(crate) report: CompactionReport,
}

/// Boundary selection and summarization requests.
pub struct CompactionPlanner;

impl CompactionPlanner {
    /// Index into `messages` where the retained tail starts.
    ///
    /// `head_len` marks the messages that always stay in the outgoing view (the system
    /// prompt), so a cut never lands inside them.
    pub fn cut(messages: &[Message], retain: RetainRule, head_len: usize) -> usize {
        let head_len = head_len.min(messages.len());
        match retain {
            RetainRule::Messages { count } => {
                let mut start = messages.len().saturating_sub(count.max(1)).max(head_len);
                // A tail may not begin with a tool result whose call was compacted away.
                // The bounds check keeps the loop safe for an empty transcript, where the
                // starting index equals the length.
                while start > head_len
                    && start < messages.len()
                    && messages[start].role == Role::Tool
                {
                    start -= 1;
                }
                start
            }
            RetainRule::Tokens { count } => {
                // The empty tail is a legal boundary, so it is the starting candidate.
                // Its retained size is zero, which puts its distance at exactly the
                // target; a tail that keeps anything must be closer than that to win.
                let target = count.max(1);
                let mut best = (messages.len(), target, 0usize);
                let mut total = 0usize;
                let mut index = messages.len();
                while index > head_len {
                    index -= 1;
                    total =
                        total.saturating_add(ContextCompactor::message_tokens(&messages[index]));
                    if messages[index].role == Role::Tool {
                        // Cutting here would orphan a tool result from its call.
                        continue;
                    }
                    let distance = total.abs_diff(target);
                    // Equal distance keeps more: the caller asked for a ceiling, not a floor.
                    if distance < best.1 || (distance == best.1 && total > best.2) {
                        best = (index, distance, total);
                    }
                }
                best.0
            }
        }
    }

    /// Build the request that asks the upstream model for a summary.
    ///
    /// `head` is replayed verbatim so the summary is written against the same
    /// instructions the agent runs under. `region` is the part being replaced, clipped to
    /// `budget` so the summarization request itself cannot overflow the window.
    pub fn summary_request(head: &[Message], region: &[Message], budget: usize) -> Vec<Message> {
        let mut messages = head.to_vec();
        let budget = budget.max(MIN_SUMMARY_BUDGET);
        // A tool call may have asked for a selected view of its result. The summary must
        // describe what the model was shown, not the unfiltered output that the
        // request-level reduction would otherwise withhold.
        let selected = crate::tool_detail::apply_result_selectors(region);
        let region: &[Message] = &selected;
        let mut body = String::new();
        let mut used = 0usize;
        let mut clipped = false;
        for message in region {
            let rendered = render(message);
            let cost = ContextCompactor::message_tokens(&Message::user(rendered.clone()));
            if used.saturating_add(cost) > budget {
                clipped = true;
                break;
            }
            used = used.saturating_add(cost);
            body.push_str(&rendered);
            body.push('\n');
        }
        if clipped {
            body.push_str("[the remainder of this transcript was omitted to fit the request]\n");
        }
        messages.push(Message::user(format!("{SUMMARY_INSTRUCTION}\n\n{body}")));
        messages
    }

    /// Wrap a model answer so later compaction passes can recognize it.
    pub fn summary_message(text: &str) -> Message {
        let mut message = Message::user(format!("[compacted history]\n{}", text.trim()));
        message.name = Some(COMPACTION_SUMMARY_NAME.into());
        message
    }
}

fn render(message: &Message) -> String {
    let mut line = match message.role {
        Role::System => "[system] ".to_string(),
        Role::User => "[user] ".to_string(),
        Role::Assistant => "[assistant] ".to_string(),
        Role::Tool => match message.tool_call_id.as_deref() {
            Some(id) => format!("[tool result id={id}] "),
            None => "[tool result] ".to_string(),
        },
    };
    line.push_str(message.text());
    for call in &message.tool_calls {
        line.push_str(&format!(
            "\n[tool call] {} {}",
            call.function.name, call.function.arguments
        ));
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{FunctionCall, ToolCall};
    use serde_json::json;

    fn call(id: &str) -> ToolCall {
        ToolCall {
            id: id.into(),
            kind: "function".into(),
            function: FunctionCall {
                name: "echo".into(),
                arguments: "{}".into(),
            },
        }
    }

    fn transcript() -> Vec<Message> {
        vec![
            Message::system("system"),
            Message::user("first"),
            Message::assistant_calls(None, vec![call("c1")]),
            Message::tool("c1", "echo", "one"),
            Message::assistant("second"),
            Message::user("third"),
            Message::assistant_calls(None, vec![call("c2")]),
            Message::tool("c2", "echo", "two"),
            Message::assistant("fourth"),
        ]
    }

    #[test]
    fn a_message_rule_never_starts_the_tail_on_a_tool_result() {
        let messages = transcript();
        // Keeping three would start on the `c2` result; the pair is kept whole instead.
        let cut = CompactionPlanner::cut(&messages, RetainRule::Messages { count: 3 }, 1);
        assert_eq!(messages[cut].role, Role::Assistant);
        assert_eq!(messages[cut].tool_calls[0].id, "c2");
        assert_eq!(cut, 6);
    }

    #[test]
    fn a_message_rule_never_cuts_into_the_protected_head() {
        let messages = transcript();
        assert_eq!(
            CompactionPlanner::cut(&messages, RetainRule::Messages { count: 99 }, 1),
            1
        );
        // A head that already covers everything leaves nothing to compact.
        assert_eq!(
            CompactionPlanner::cut(&messages, RetainRule::Messages { count: 1 }, messages.len()),
            messages.len()
        );
    }

    #[test]
    fn a_token_rule_picks_the_closest_boundary_and_may_exceed_the_target() {
        let messages = transcript();
        let tail = ContextCompactor::message_tokens(&messages[8]);
        // A target just under the last message must keep that message: one message over
        // is closer than the empty tail.
        let cut = CompactionPlanner::cut(&messages, RetainRule::Tokens { count: tail - 1 }, 1);
        assert_eq!(cut, 8);
        assert_eq!(messages[cut].role, Role::Assistant);
    }

    #[test]
    fn a_token_rule_keeps_a_tool_pair_together() {
        let messages = transcript();
        // Cumulative size of the retained tail when the cut lands on the second tool
        // exchange: the assistant call plus its result plus the final message.
        let pair = ContextCompactor::message_tokens(&messages[6])
            + ContextCompactor::message_tokens(&messages[7])
            + ContextCompactor::message_tokens(&messages[8]);
        let cut = CompactionPlanner::cut(&messages, RetainRule::Tokens { count: pair }, 1);
        assert_eq!(
            cut, 6,
            "the boundary lands on the assistant call, not its result"
        );
        assert_eq!(messages[cut].role, Role::Assistant);
        assert_eq!(messages[cut].tool_calls[0].id, "c2");
    }

    #[test]
    fn a_token_rule_never_leaves_a_tool_result_without_its_call() {
        let messages = transcript();
        // Every candidate size is tried; a cut on a tool result is never selected.
        for count in 1..=60 {
            let cut = CompactionPlanner::cut(&messages, RetainRule::Tokens { count }, 1);
            if cut < messages.len() {
                assert_ne!(
                    messages[cut].role,
                    Role::Tool,
                    "count {count} produced an orphaned tool result"
                );
            }
        }
    }

    #[test]
    fn a_token_rule_compacts_everything_when_nothing_is_closer() {
        let messages = transcript();
        // Keeping nothing is a legal boundary and, for a tiny target, the closest one.
        let cut = CompactionPlanner::cut(&messages, RetainRule::Tokens { count: 1 }, 1);
        assert_eq!(cut, messages.len());
    }

    #[test]
    fn policy_resolution_prefers_a_model_entry_over_a_route_entry() {
        let config: CompactionConfig = serde_json::from_value(json!({
            "threshold_tokens": 1000,
            "retain": {"mode": "messages", "count": 4},
            "models": {
                "route-a": {"threshold_tokens": 2000},
                "upstream-b": {
                    "threshold_tokens": 3000,
                    "retain": {"mode": "tokens", "count": 900}
                },
                "off": {"threshold_tokens": 0}
            }
        }))
        .unwrap();
        config.validate().unwrap();

        let model = config
            .policy_for(Some("route-a"), Some("upstream-b"))
            .unwrap();
        assert_eq!(model.threshold_tokens, 3000);
        assert_eq!(model.retain, RetainRule::Tokens { count: 900 });

        let route = config.policy_for(Some("route-a"), Some("unknown")).unwrap();
        assert_eq!(route.threshold_tokens, 2000);
        assert_eq!(route.retain, RetainRule::Messages { count: 4 });

        assert!(config.policy_for(Some("off"), Some("off")).is_none());
        assert_eq!(
            config
                .policy_for(Some("none"), None)
                .unwrap()
                .threshold_tokens,
            1000
        );
    }

    #[test]
    fn a_document_without_a_threshold_never_compacts() {
        let config = CompactionConfig::default();
        assert!(!config.is_enabled());
        assert!(config.policy_for(Some("route"), None).is_none());
        assert!(CompactionConfig {
            models: BTreeMap::from([(
                "m".to_string(),
                ModelCompactionRule {
                    threshold_tokens: 10,
                    retain: None
                }
            )]),
            ..CompactionConfig::default()
        }
        .is_enabled());
    }

    #[test]
    fn validation_rejects_a_zero_retain_count_and_echoes_nothing() {
        let config: CompactionConfig =
            serde_json::from_value(json!({"retain": {"mode": "tokens", "count": 0}})).unwrap();
        let error = config.validate().unwrap_err();
        assert!(error.contains("at least one"));
        let unknown = serde_json::from_value::<CompactionConfig>(
            json!({"retain": {"mode": "pages", "count": 1}}),
        );
        assert!(unknown.is_err());
    }

    #[test]
    fn the_summary_request_replays_the_head_and_clips_the_region() {
        let head = vec![Message::system("system")];
        let region = vec![Message::user("x".repeat(40_000))];
        let request = CompactionPlanner::summary_request(&head, &region, 64);
        assert_eq!(request[0].role, Role::System);
        assert_eq!(request.len(), 2);
        let body = request[1].text();
        assert!(body.contains("Summarize the conversation"));
        assert!(body.contains("was omitted to fit the request"));
        assert!(!body.contains(&"x".repeat(40_000)));
    }

    #[test]
    fn a_summary_message_is_recognizable() {
        let message = CompactionPlanner::summary_message("  kept facts  ");
        assert_eq!(message.role, Role::User);
        assert_eq!(message.name.as_deref(), Some(COMPACTION_SUMMARY_NAME));
        assert!(message.text().contains("kept facts"));
        assert!(!message.text().contains("  kept facts  "));
    }

    #[test]
    fn the_summary_request_shows_the_selected_view_not_the_unfiltered_result() {
        let call = ToolCall {
            id: "c1".into(),
            kind: "function".into(),
            function: FunctionCall {
                name: "read_file".into(),
                arguments: json!({
                    "path": "notes.md",
                    "result_selector": {"mode": "line_range", "start_line": 2, "end_line": 2}
                })
                .to_string(),
            },
        };
        let region = vec![
            Message::assistant_calls(None, vec![call]),
            Message::tool(
                "c1",
                "read_file",
                "OK: private line one\nkept line two\nprivate line three",
            ),
        ];
        let request = CompactionPlanner::summary_request(&[], &region, 4096);
        // 空 head 时摘要请求只有一条 user 消息，正文就在里面
        let body = request[0].text();
        assert!(body.contains("2: kept line two"));
        assert!(!body.contains("private line one"), "{body}");
        assert!(!body.contains("private line three"), "{body}");
    }
}
