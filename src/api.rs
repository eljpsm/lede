//! The one HTTP call. The request body is the lowest common denominator of
//! the chat-completions wire format, model and messages only, so any
//! OpenAI-compatible provider accepts it; response parsing ignores every
//! field it does not need for the same reason.

use std::time::Duration;

use anyhow::Context;
use serde::{Deserialize, Serialize};

use crate::auth::Authorization;

/// One message in the conversation. `role` is `&'static str` because lede
/// only ever sends its own three wire strings: "system", "user", and
/// "assistant" (the last one when the retry replays the model's reply).
#[derive(Serialize)]
pub(crate) struct ChatMessage {
    pub role: &'static str,
    pub content: String,
}

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: &'a [ChatMessage],
}

#[derive(Deserialize)]
struct ChatResponse {
    choices: Vec<Choice>,
}

#[derive(Deserialize)]
struct Choice {
    message: ChoiceMessage,
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct ChoiceMessage {
    content: Option<String>,
}

/// The error shape most providers return. Parsed best-effort: a body that
/// is something else is shown as it is, up to 500 characters.
#[derive(Deserialize)]
struct ApiError {
    error: ApiErrorBody,
}

#[derive(Deserialize)]
struct ApiErrorBody {
    message: String,
}

/// The agent shared by every call in one run, so the subject-shortening
/// retry reuses the first call's connection instead of paying a second
/// TCP and TLS handshake.
///
/// status-as-error is off because a non-2xx body carries the provider's
/// own error message, which beats a bare status code on stderr. Redirects
/// are off because following one drops the key and the body. The
/// global timeout is generous for slow local models but still ends a hung
/// provider; without one, `git commit -m "$(lede generate)"` blocks forever.
/// The connect timeout is short because ureq tries one address at a time, so
/// broken IPv6 would hold up every run.
pub(crate) fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(120)))
        .timeout_connect(Some(Duration::from_secs(10)))
        .build()
        .into()
}

/// One chat-completions call, returning the assistant's text. Takes the
/// full message list rather than a fixed system-and-user pair so the
/// subject-shortening retry in `app` can extend the conversation.
pub(crate) fn chat(
    agent: &ureq::Agent,
    base_url: &str,
    model: &str,
    authorization: &Authorization,
    messages: &[ChatMessage],
) -> anyhow::Result<String> {
    let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));
    let mut request = agent.post(&url);
    if let Authorization::Bearer(key) = authorization {
        request = request.header("Authorization", &format!("Bearer {key}"));
    }
    let mut response = request
        .send_json(ChatRequest { model, messages })
        .with_context(|| format!("request to {url} failed"))?;

    let status = response.status();
    if status.is_redirection()
        && let Some(location) = response.headers().get("location")
    {
        anyhow::bail!("{url} redirects to {location:?} (check base_url)");
    }
    let body = response
        .body_mut()
        .read_to_vec()
        .with_context(|| format!("failed to read API response (HTTP {})", status.as_u16()))?;
    // Some providers report an error with status 200.
    let parsed = match serde_json::from_slice::<ChatResponse>(&body) {
        Ok(parsed) if status.is_success() => parsed,
        _ => {
            let text = String::from_utf8_lossy(&body);
            let detail = serde_json::from_str::<ApiError>(&text)
                .map(|parsed| parsed.error.message)
                .unwrap_or_else(|_| text.trim().chars().take(500).collect());
            anyhow::bail!("API error (HTTP {}): {detail}", status.as_u16());
        }
    };
    let choice = parsed
        .choices
        .into_iter()
        .next()
        .context("API returned no choices")?;
    // Bad reasons are listed because providers name the good ones freely.
    if let Some(reason @ ("length" | "content_filter" | "error")) = choice.finish_reason.as_deref()
    {
        anyhow::bail!("API cut the reply short (finish_reason {reason})");
    }
    Ok(choice.message.content.unwrap_or_default())
}
