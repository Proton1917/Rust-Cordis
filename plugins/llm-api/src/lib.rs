#![forbid(unsafe_code)]
//! `cordis.llm@1.0` 契约：支持模型同步文本补全与经 `cordis.byte-stream@1.0` 的流式分块输出。

use cordis_sdk::{Result, Service};
use serde::{Deserialize, Serialize};
use stream_api::ByteStream;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<ChatMessage>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatResponse {
    pub model: String,
    pub content: String,
    pub finish_reason: String,
}

#[cordis_sdk::interface(name = "cordis.llm", version = "1.0")]
pub trait Llm: Send + Sync {
    async fn complete(&self, request: ChatRequest) -> Result<ChatResponse>;
    async fn stream_complete(&self, request: ChatRequest) -> Result<Service<dyn ByteStream>>;
}
