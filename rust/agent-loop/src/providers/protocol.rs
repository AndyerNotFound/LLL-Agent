//! Wire protocol identity for the native provider adapters.
//!
//! A [`Protocol`] is *not* an interchangeable serialization mode. Each variant
//! names one exact provider wire API with its own request body, response body and
//! streaming event grammar. The codecs in [`crate::providers::codecs`] implement
//! only the subset documented in their module headers, and they never translate
//! one protocol's opaque metadata into another protocol's fields.
//!
//! # Base URL convention
//!
//! [`RequestOptions::base_url`](crate::providers::codecs::RequestOptions::base_url)
//! is always the *API root*, never a full endpoint:
//!
//! | protocol            | default root                                | endpoint                |
//! |---------------------|---------------------------------------------|-------------------------|
//! | `openai_chat`       | `https://api.openai.com/v1`                 | `/chat/completions`     |
//! | `openai_responses`  | `https://api.openai.com/v1`                 | `/responses`            |
//! | `anthropic`         | `https://api.anthropic.com/v1`              | `/messages`             |
//! | `gemini`            | `https://generativelanguage.googleapis.com/v1beta` | `/models/{model}:generateContent` |
//!
//! [`Protocol::endpoint`] appends the endpoint deterministically: a base URL that
//! already ends with the endpoint (a common configuration mistake) is not
//! duplicated. Base URLs carrying credentials, a query or a fragment are
//! rejected instead of being silently rewritten; Gemini streaming adds
//! `alt=sse` itself, so a caller-supplied query could never be merged safely.

use crate::model::{ModelFailure, ModelFailureKind};
use crate::network::Url;
use serde::{Deserialize, Serialize};

/// Longest accepted base URL, in bytes.
const MAX_BASE_URL_LEN: usize = 16_384;
/// Longest accepted model identifier, in bytes.
const MAX_MODEL_ID_LEN: usize = 256;
/// Longest accepted API version token, in bytes.
const MAX_VERSION_LEN: usize = 32;

fn invalid(detail: impl Into<String>) -> ModelFailure {
    ModelFailure::new(ModelFailureKind::Fatal, detail)
}

/// Provider wire protocol. Serializes as the snake_case identifier used in host
/// settings files.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    /// OpenAI Chat Completions: `POST {base}/chat/completions`.
    OpenaiChat,
    /// OpenAI Responses: `POST {base}/responses`.
    OpenaiResponses,
    /// Anthropic Messages: `POST {base}/messages`.
    Anthropic,
    /// Google Gemini native generation: `POST {base}/models/{model}:generateContent`.
    ///
    /// Only the native `generateContent` / `streamGenerateContent` surface is
    /// implemented. Newer Gemini interaction APIs are deliberately not pretended
    /// to share this wire format.
    Gemini,
}

impl Protocol {
    /// Stable lowercase identifier, identical to the serde representation.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::OpenaiChat => "openai_chat",
            Self::OpenaiResponses => "openai_responses",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
        }
    }

    /// Namespace this protocol's codec owns inside
    /// [`Message::provider_metadata`](crate::model::Message::provider_metadata).
    pub fn metadata_namespace(&self) -> &'static str {
        self.as_str()
    }

    /// API root (without any endpoint suffix) used when a host configures none.
    pub fn default_base_url(&self) -> &'static str {
        match self {
            Self::OpenaiChat | Self::OpenaiResponses => "https://api.openai.com/v1",
            Self::Anthropic => "https://api.anthropic.com/v1",
            Self::Gemini => "https://generativelanguage.googleapis.com/v1beta",
        }
    }

    /// Endpoint suffix appended to the API root.
    pub fn endpoint_path(&self, model: &str, stream: bool) -> Result<String, ModelFailure> {
        match self {
            Self::OpenaiChat => Ok("/chat/completions".to_string()),
            Self::OpenaiResponses => Ok("/responses".to_string()),
            Self::Anthropic => Ok("/messages".to_string()),
            Self::Gemini => {
                let model = model_id(model)?;
                let verb = stream_verb(stream);
                Ok(format!("/models/{model}:{verb}"))
            }
        }
    }

    /// Absolute request URL for `base_url` (an API root).
    ///
    /// `api_version` only affects protocols that expose a version control:
    /// Anthropic turns it into the `anthropic-version` header (see
    /// [`crate::providers::codecs::build_request`]) and Gemini replaces a
    /// trailing version path segment (e.g. `v1beta` -> `v1`). OpenAI ignores it.
    pub fn endpoint(
        &self,
        base_url: &str,
        model: &str,
        api_version: Option<&str>,
        stream: bool,
    ) -> Result<String, ModelFailure> {
        if base_url.is_empty() || base_url.len() > MAX_BASE_URL_LEN {
            return Err(invalid("model base URL is empty or too long"));
        }
        if base_url
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(invalid("model base URL contains control characters"));
        }
        let mut url =
            Url::parse(base_url).map_err(|_| invalid("model base URL is not a valid URL"))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(invalid("model base URL must use http or https"));
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(invalid("model base URL must not embed credentials"));
        }
        if url.query().is_some() || url.fragment().is_some() {
            return Err(invalid("model base URL must not carry a query or fragment"));
        }
        if *self != Self::Gemini {
            body_model(model)?;
        }
        let mut base = url.path().trim_end_matches('/').to_string();
        if let Some(version) = api_version {
            check_version(version)?;
            if *self == Self::Gemini {
                base = replace_version_segment(&base, version);
            }
        }
        url.set_path(&self.join_path(&base, model, stream)?);
        if *self == Self::Gemini && stream {
            // `streamGenerateContent` only emits increments when asked for SSE.
            url.set_query(Some("alt=sse"));
        }
        Ok(url.into())
    }

    /// Append the endpoint to an already normalized base path.
    fn join_path(&self, base: &str, model: &str, stream: bool) -> Result<String, ModelFailure> {
        let base = base.trim_end_matches('/');
        match self {
            Self::OpenaiChat => Ok(format!(
                "{}{}",
                strip_once(base, "/chat/completions"),
                "/chat/completions"
            )),
            Self::OpenaiResponses => Ok(format!(
                "{}{}",
                strip_once(base, "/responses"),
                "/responses"
            )),
            Self::Anthropic => Ok(format!("{}{}", strip_once(base, "/messages"), "/messages")),
            Self::Gemini => {
                let model = model_id(model)?;
                let verb = stream_verb(stream);
                let base = strip_gemini_verb(base).unwrap_or_else(|| base.to_string());
                let base = base.trim_end_matches('/');
                let root = base.strip_suffix("/models").unwrap_or(base);
                Ok(format!("{root}/models/{model}:{verb}"))
            }
        }
    }
}

fn stream_verb(stream: bool) -> &'static str {
    if stream {
        "streamGenerateContent"
    } else {
        "generateContent"
    }
}

/// Drop one trailing copy of `suffix`, so a fully qualified base URL is not
/// turned into a doubled endpoint path.
fn strip_once<'a>(base: &'a str, suffix: &str) -> &'a str {
    base.strip_suffix(suffix).unwrap_or(base)
}

/// Strips a complete `.../models/<model>:generateContent` tail, if present.
fn strip_gemini_verb(base: &str) -> Option<String> {
    for verb in [":streamGenerateContent", ":generateContent"] {
        if let Some(head) = base.strip_suffix(verb) {
            let head = head.trim_end_matches('/');
            let head = match head.rfind('/') {
                Some(index) => head[..index].trim_end_matches('/'),
                None => "",
            };
            let head = head.strip_suffix("/models").unwrap_or(head);
            return Some(head.trim_end_matches('/').to_string());
        }
    }
    None
}

/// Replaces a trailing `v1`/`v1beta`/`v1alpha` style segment.
fn replace_version_segment(path: &str, version: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(index) => {
            if is_version_segment(&trimmed[index + 1..]) {
                format!("{}/{version}", &trimmed[..index])
            } else {
                trimmed.to_string()
            }
        }
        None if is_version_segment(trimmed) => format!("/{version}"),
        None => trimmed.to_string(),
    }
}

fn is_version_segment(segment: &str) -> bool {
    let mut chars = segment.chars();
    matches!(chars.next(), Some('v')) && chars.next().is_some_and(|c| c.is_ascii_digit())
}

/// Validates a model identifier and normalizes an optional `models/` prefix.
/// Validate a model identifier that is only ever placed in a request body.
///
/// OpenAI-style protocols send the model as JSON, so a space or control character
/// would silently become a malformed upstream identifier. Slashes stay legal
/// because aggregators use `vendor/model` names; Gemini additionally applies the
/// stricter path-safe [`model_id`] because its name is part of the URL.
pub(crate) fn body_model(model: &str) -> Result<&str, ModelFailure> {
    if model.is_empty() || model.len() > MAX_MODEL_ID_LEN {
        return Err(invalid("model id is empty or too long"));
    }
    if model.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(invalid(
            "model id contains whitespace or control characters",
        ));
    }
    Ok(model)
}

pub(crate) fn model_id(model: &str) -> Result<&str, ModelFailure> {
    let model = model.strip_prefix("models/").unwrap_or(model);
    if model.is_empty() || model.len() > MAX_MODEL_ID_LEN {
        return Err(invalid("model id is empty or too long"));
    }
    let ok = model
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '~'));
    if !ok {
        return Err(invalid("model id contains unsupported characters"));
    }
    Ok(model)
}

/// Validates a header-safe version token; values with control characters or
/// whitespace could smuggle a second header line.
pub(crate) fn check_version(version: &str) -> Result<(), ModelFailure> {
    if version.is_empty() || version.len() > MAX_VERSION_LEN {
        return Err(invalid("api version is empty or too long"));
    }
    let ok = version
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    if !ok {
        return Err(invalid("api version contains unsupported characters"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_base_urls_are_api_roots() {
        assert_eq!(
            Protocol::OpenaiChat.default_base_url(),
            "https://api.openai.com/v1"
        );
        assert_eq!(
            Protocol::OpenaiResponses.default_base_url(),
            "https://api.openai.com/v1"
        );
        assert_eq!(
            Protocol::Anthropic.default_base_url(),
            "https://api.anthropic.com/v1"
        );
        assert_eq!(
            Protocol::Gemini.default_base_url(),
            "https://generativelanguage.googleapis.com/v1beta"
        );
    }

    #[test]
    fn protocols_serialize_as_snake_case() {
        let cases = [
            (Protocol::OpenaiChat, "\"openai_chat\""),
            (Protocol::OpenaiResponses, "\"openai_responses\""),
            (Protocol::Anthropic, "\"anthropic\""),
            (Protocol::Gemini, "\"gemini\""),
        ];
        for (protocol, encoded) in cases {
            assert_eq!(serde_json::to_string(&protocol).unwrap(), encoded);
            let decoded: Protocol = serde_json::from_str(encoded).unwrap();
            assert_eq!(decoded, protocol);
            assert_eq!(protocol.metadata_namespace(), protocol.as_str());
        }
    }

    #[test]
    fn endpoints_are_appended_to_the_api_root() {
        assert_eq!(
            Protocol::OpenaiChat
                .endpoint("https://api.openai.com/v1", "gpt-4o", None, false)
                .unwrap(),
            "https://api.openai.com/v1/chat/completions"
        );
        assert_eq!(
            Protocol::OpenaiResponses
                .endpoint("https://api.openai.com/v1", "gpt-4o", None, true)
                .unwrap(),
            "https://api.openai.com/v1/responses"
        );
        assert_eq!(
            Protocol::Anthropic
                .endpoint("https://api.anthropic.com/v1", "claude-x", None, true)
                .unwrap(),
            "https://api.anthropic.com/v1/messages"
        );
    }

    #[test]
    fn duplicated_endpoint_suffixes_are_not_doubled() {
        assert_eq!(
            Protocol::OpenaiChat
                .endpoint(
                    "https://api.openai.com/v1/chat/completions/",
                    "gpt-4o",
                    None,
                    false
                )
                .unwrap(),
            "https://api.openai.com/v1/chat/completions"
        );
        assert_eq!(
            Protocol::Anthropic
                .endpoint(
                    "https://api.anthropic.com/v1/messages",
                    "claude",
                    None,
                    false
                )
                .unwrap(),
            "https://api.anthropic.com/v1/messages"
        );
        assert_eq!(
            Protocol::OpenaiResponses
                .endpoint("https://api.openai.com/v1/responses", "gpt-4o", None, false)
                .unwrap(),
            "https://api.openai.com/v1/responses"
        );
    }

    #[test]
    fn gemini_endpoints_cover_root_and_qualified_bases() {
        assert_eq!(
            Protocol::Gemini
                .endpoint(
                    "https://generativelanguage.googleapis.com/v1beta",
                    "gemini-2.0-flash",
                    None,
                    false
                )
                .unwrap(),
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.0-flash:generateContent"
        );
        assert_eq!(
            Protocol::Gemini
                .endpoint(
                    "https://generativelanguage.googleapis.com/v1beta",
                    "models/gemini-2.0-flash",
                    None,
                    true
                )
                .unwrap(),
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.0-flash:streamGenerateContent?alt=sse"
        );
        assert_eq!(
            Protocol::Gemini
                .endpoint(
                    "https://generativelanguage.googleapis.com/v1beta/models",
                    "gemini-2.0-flash",
                    None,
                    false
                )
                .unwrap(),
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.0-flash:generateContent"
        );
        assert_eq!(
            Protocol::Gemini
                .endpoint(
                    "https://generativelanguage.googleapis.com/v1beta/models/gemini-pro:generateContent",
                    "gemini-2.0-flash",
                    None,
                    false
                )
                .unwrap(),
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.0-flash:generateContent"
        );
        assert_eq!(
            Protocol::Gemini
                .endpoint(
                    "https://generativelanguage.googleapis.com/v1beta",
                    "gemini-2.0-flash",
                    Some("v1"),
                    false
                )
                .unwrap(),
            "https://generativelanguage.googleapis.com/v1/models/gemini-2.0-flash:generateContent"
        );
    }

    #[test]
    fn unsafe_base_urls_are_rejected() {
        let url_with_query = Protocol::OpenaiChat.endpoint(
            "https://api.openai.com/v1?key=secret",
            "gpt-4o",
            None,
            false,
        );
        assert_eq!(url_with_query.unwrap_err().kind, ModelFailureKind::Fatal);
        assert!(Protocol::OpenaiChat
            .endpoint("https://user:pass@api.openai.com/v1", "gpt-4o", None, false)
            .is_err());
        assert!(Protocol::OpenaiChat
            .endpoint("ftp://api.openai.com/v1", "gpt-4o", None, false)
            .is_err());
        assert!(Protocol::OpenaiChat
            .endpoint("https://api.openai.com/v1", "gpt 4o", None, false)
            .is_err());
        assert!(Protocol::Anthropic
            .endpoint("https://api.anthropic.com/v1", "claude\topus", None, false)
            .is_err());
        // Aggregator-style names stay legal: only whitespace is rejected for
        // body-only protocols, not the path separator.
        assert!(Protocol::OpenaiChat
            .endpoint(
                "https://openrouter.ai/api/v1",
                "anthropic/claude-sonnet-4",
                None,
                false
            )
            .is_ok());
        assert!(Protocol::Gemini
            .endpoint(
                "https://generativelanguage.googleapis.com/v1beta",
                "gemini/../x",
                None,
                false
            )
            .is_err());
        assert!(Protocol::Anthropic
            .endpoint(
                "https://api.anthropic.com/v1",
                "claude",
                Some("2023-06-01\n-x"),
                false
            )
            .is_err());
    }

    #[test]
    fn endpoint_path_matches_resolved_endpoint() {
        for protocol in [
            Protocol::OpenaiChat,
            Protocol::OpenaiResponses,
            Protocol::Anthropic,
            Protocol::Gemini,
        ] {
            let path = protocol.endpoint_path("gemini-2.0-flash", true).unwrap();
            let url = protocol
                .endpoint(protocol.default_base_url(), "gemini-2.0-flash", None, true)
                .unwrap();
            assert!(url.contains(&path), "{url} should contain {path}");
        }
    }
}
