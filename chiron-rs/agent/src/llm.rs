use anyhow::{anyhow, Context, Result};
use reqwest::Client;
use serde_json::{json, Value};

use crate::types::Provider;

/// Extract the assistant's text from an Anthropic `content` block array.
/// With extended thinking on, `content[0]` is a `"thinking"` block and the
/// reply text is a later `"text"` block, not index 0 — so this scans for
/// type `"text"` rather than assuming a fixed position.
fn anthropic_text(resp: &Value) -> Result<String> {
    resp["content"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|block| block["type"] == "text")
        .and_then(|block| block["text"].as_str())
        .map(str::to_string)
        .ok_or_else(|| anyhow!("no text block in Anthropic response content: {resp}"))
}

/// One piece of a system prompt. `cache` marks it as a candidate for
/// Anthropic prompt caching (`cache_control: {"type": "ephemeral"}`) — set
/// it on blocks whose content is either constant for the whole session
/// (role framing, concept, textbook excerpt) or append-only (the
/// `Chiron:`/`You:` transcript, which only grows, so its prefix matches
/// what was cached on the previous turn). Leave it false on anything that
/// changes shape between calls in ways that don't share a prefix (short
/// stage-specific instructions, gap lists) — caching those has no reuse
/// to pay off and just spends the cache-write premium for nothing.
///
/// Anthropic silently no-ops `cache_control` on a block under its minimum
/// cacheable size (1024 tokens for Sonnet/Opus, 2048 for Haiku) rather
/// than erroring, so marking a block `cache: true` is always safe even
/// when it turns out to be too small to matter.
pub struct SystemBlock {
    pub text: String,
    pub cache: bool,
}

impl SystemBlock {
    pub fn cached(text: impl Into<String>) -> Self {
        Self { text: text.into(), cache: true }
    }

    pub fn plain(text: impl Into<String>) -> Self {
        Self { text: text.into(), cache: false }
    }
}

fn system_text(system: &[SystemBlock]) -> String {
    system.iter().map(|b| b.text.as_str()).collect::<Vec<_>>().join("\n\n")
}

/// Send a system+user message pair to the configured LLM provider.
/// Returns the assistant's text response. SYSTEM is a list of blocks, not
/// one flat string, so the caller can mark which parts are worth caching
/// (see `SystemBlock`) — this matters most for Anthropic, whose
/// `cache_control` is opt-in per block; OpenAI-compatible endpoints that
/// support caching at all (e.g. the real OpenAI API) do it automatically
/// on any stable prefix, so blocks are still ordered stable-content-first
/// there even though `cache` itself is a no-op on that branch.
pub async fn chat(client: &Client, provider: &Provider, system: &[SystemBlock], user: &str) -> Result<String> {
    match provider {
        Provider::Rhumbline { socket, .. } => {
            let request = Client::builder()
                .no_proxy()
                .unix_socket(socket.clone())
                .timeout(std::time::Duration::from_secs(310))
                .build()?
                .post("http://localhost/v1/messages");
            messages(request, provider, Value::String(system_text(system)), user).await
        }
        Provider::Anthropic { api_key, base_url, .. } => {
            let url = format!("{}/v1/messages", base_url.trim_end_matches('/'));
            let blocks = system.iter().map(|block| {
                let mut v = json!({"type": "text", "text": block.text});
                if block.cache {
                    v["cache_control"] = json!({"type": "ephemeral"});
                }
                v
            }).collect();
            let request = client.post(url).header("x-api-key", api_key);
            messages(request, provider, Value::Array(blocks), user).await
        }
        Provider::OpenAICompat { base_url, api_key, model } => {
            let url = format!(
                "{}/v1/chat/completions",
                base_url.trim_end_matches('/')
            );
            let resp: Value = client
                .post(&url)
                .header("Authorization", format!("Bearer {}", api_key))
                .header("content-type", "application/json")
                .json(&json!({
                    "model": model,
                    "messages": [
                        {"role": "system", "content": system_text(system)},
                        {"role": "user",   "content": user}
                    ]
                }))
                .send()
                .await
                .context("OpenAI-compat request failed")?
                .error_for_status()
                .context("OpenAI-compat API error")?
                .json()
                .await
                .context("OpenAI-compat response parse failed")?;

            Ok(resp["choices"][0]["message"]["content"]
                .as_str()
                .unwrap_or("")
                .to_string())
        }
    }
}

async fn messages(
    request: reqwest::RequestBuilder,
    provider: &Provider,
    system_json: Value,
    user: &str,
) -> Result<String> {
    let resp: Value = request
        .header("anthropic-version", "2023-06-01")
        .header("content-type", "application/json")
        .json(&json!({
            "model": model_name(provider),
            "max_tokens": 1024,
            "system": system_json,
            "messages": [{"role": "user", "content": user}]
        }))
        .send()
        .await
        .with_context(|| format!("{} request failed", provider_name(provider)))?
        .error_for_status()
        .with_context(|| format!("{} API error", provider_name(provider)))?
        .json()
        .await
        .with_context(|| format!("{} response parse failed", provider_name(provider)))?;

    anthropic_text(&resp)
}

pub fn provider_name(p: &Provider) -> &'static str {
    match p {
        Provider::Rhumbline { .. }    => "rhumbline",
        Provider::Anthropic { .. }    => "anthropic",
        Provider::OpenAICompat { .. } => "openai-compat",
    }
}

pub fn model_name(p: &Provider) -> &str {
    match p {
        Provider::Rhumbline { model, .. } | Provider::Anthropic { model, .. } => model,
        Provider::OpenAICompat { model, .. } => model,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rhumbline_sends_messages_over_socket_without_credentials() -> Result<()> {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
        use tokio::net::UnixListener;

        let socket = std::env::temp_dir().join(format!("{}.sock", uuid::Uuid::new_v4()));
        let listener = UnixListener::bind(&socket)?;
        let provider = Provider::Rhumbline { model: "sonnet".into(), socket: socket.clone() };
        assert_eq!(provider_name(&provider), "rhumbline");
        let serve = async {
            let (stream, _) = listener.accept().await?;
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            reader.read_line(&mut line).await?;
            assert_eq!(line, "POST /v1/messages HTTP/1.1\r\n");
            let mut length = None;
            loop {
                line.clear();
                anyhow::ensure!(reader.read_line(&mut line).await? > 0, "incomplete headers");
                if line == "\r\n" {
                    break;
                }
                let header = line.to_ascii_lowercase();
                assert!(!header.starts_with("x-api-key:") && !header.starts_with("authorization:"));
                if let Some(n) = header.strip_prefix("content-length:") {
                    length = Some(n.trim().parse::<usize>()?);
                }
            }
            let mut body = vec![0; length.context("missing length")?];
            reader.read_exact(&mut body).await?;
            let request: Value = serde_json::from_slice(&body)?;
            assert_eq!(request["system"], "Guide\n\nDetails");
            assert_eq!(request["messages"], json!([{"role":"user", "content":"Question"}]));
            assert_eq!(request["model"], "sonnet");
            let reply = r#"{"content":[{"type":"text","text":"answer"}]}"#;
            let response = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{reply}", reply.len());
            reader.get_mut().write_all(response.as_bytes()).await?;
            Ok::<_, anyhow::Error>(())
        };
        let blocks = [SystemBlock::cached("Guide"), SystemBlock::plain("Details")];
        let client = Client::new();
        let result = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::try_join!(serve, chat(&client, &provider, &blocks, "Question"))
        }).await;
        std::fs::remove_file(socket)?;
        assert_eq!(result??.1, "answer");
        Ok(())
    }

    #[test]
    fn provider_names_are_stable() {
        let anth = Provider::Anthropic {
            api_key: "k".into(),
            model: "claude-sonnet-4-6".into(),
            base_url: "https://api.anthropic.com".into(),
        };
        assert_eq!(provider_name(&anth), "anthropic");
        assert_eq!(model_name(&anth), "claude-sonnet-4-6");

        let compat = Provider::OpenAICompat {
            base_url: "https://api.groq.com/openai".into(),
            api_key: "k".into(),
            model: "llama3-70b-8192".into(),
        };
        assert_eq!(provider_name(&compat), "openai-compat");
    }
}
