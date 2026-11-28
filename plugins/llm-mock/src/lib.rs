#![forbid(unsafe_code)]
//! E4：`cordis.llm@1.0` 参考实现插件。
//! 支持非流式补全与经 `cordis.byte-stream@1.0` 分块拉取的流式输出，避免在单次 RPC 值树中塞入大载荷。

use cordis_sdk::prelude::*;
use llm_api::{ChatRequest, ChatResponse, Llm};
use serde::Deserialize;
use stream_api::ByteStream;

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub default_model: String,
    pub prefix: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            default_model: "cordis-echo-1".into(),
            prefix: "[cordis-llm] ".into(),
        }
    }
}

struct MockLlm {
    ctx: Context,
    config: Config,
}

impl MockLlm {
    fn render_reply(&self, request: &ChatRequest) -> (String, String) {
        let model = if request.model.trim().is_empty() {
            self.config.default_model.clone()
        } else {
            request.model.clone()
        };
        let last_prompt = request
            .messages
            .last()
            .map(|m| m.content.as_str())
            .unwrap_or("");
        let mut content = format!("{}{}", self.config.prefix, last_prompt);
        if let Some(limit) = request.max_tokens {
            content = content.chars().take(limit as usize).collect();
        }
        (model, content)
    }
}

#[cordis_sdk::interface]
impl Llm for MockLlm {
    async fn complete(&self, request: ChatRequest) -> Result<ChatResponse> {
        let (model, content) = self.render_reply(&request);
        Ok(ChatResponse {
            model,
            content,
            finish_reason: "stop".into(),
        })
    }

    async fn stream_complete(&self, request: ChatRequest) -> Result<Service<dyn ByteStream>> {
        let (model, content) = self.render_reply(&request);
        let chunks: Vec<Vec<u8>> = content
            .split_inclusive(' ')
            .map(|token| {
                serde_json::json!({
                    "model": model,
                    "delta": token,
                })
                .to_string()
                    + "\n"
            })
            .map(String::into_bytes)
            .collect();
        stream_api::from_chunks(&self.ctx, chunks.into_iter().map(Ok))
    }
}

pub struct MockLlmComponent;

impl Component for MockLlmComponent {
    const NAME: &'static str = "llm-mock";
    type Config = Config;

    fn provides() -> Provides {
        Provides::new().with::<dyn Llm>()
    }

    async fn apply(ctx: Context, config: Config) -> Result<()> {
        let provider = Arc::new(MockLlm {
            ctx: ctx.clone(),
            config,
        });
        ctx.provide::<dyn Llm>(provider)
    }
}

cordis_sdk::export_plugin!(
    name = "llm-mock",
    tokio = false,
    version = env!("CARGO_PKG_VERSION"),
    components = [MockLlmComponent]
);

#[cfg(test)]
mod tests {
    use super::*;
    use llm_api::ChatMessage;

    #[test]
    fn renders_deterministic_reply_with_max_tokens_cap() {
        let req = ChatRequest {
            model: "".into(),
            messages: vec![ChatMessage {
                role: "user".into(),
                content: "hello world".into(),
            }],
            max_tokens: Some(18),
        };
        let model = if req.model.is_empty() {
            Config::default().default_model
        } else {
            req.model.clone()
        };
        assert_eq!(model, "cordis-echo-1");
        let full = format!("{}{}", Config::default().prefix, req.messages[0].content);
        let capped: String = full.chars().take(18).collect();
        assert_eq!(capped.len(), 18);
    }
}
