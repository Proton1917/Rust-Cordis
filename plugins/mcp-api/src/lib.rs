#![forbid(unsafe_code)]
//! `cordis.mcp@1.0` 与 `cordis.mcp-tool@1.0` 契约：将任意插件工具动态暴露为标准 MCP Server。

use cordis_sdk::{Result, Service};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub input_schema_json: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolResult {
    pub content_json: String,
    #[serde(default)]
    pub is_error: bool,
}

#[cordis_sdk::interface(name = "cordis.mcp-tool", version = "1.0")]
pub trait McpTool: Send + Sync {
    async fn invoke(&self, arguments_json: &str) -> Result<ToolResult>;
}

#[cordis_sdk::interface(name = "cordis.mcp", version = "1.0")]
pub trait Mcp: Send + Sync {
    async fn register_tool(&self, spec: ToolSpec, handler: Service<dyn McpTool>) -> Result<u64>;
    async fn unregister_tool(&self, id: u64) -> Result<()>;
    fn list_tools(&self) -> Result<Vec<ToolSpec>>;
    async fn call_tool(&self, name: &str, arguments_json: &str) -> Result<ToolResult>;
}
