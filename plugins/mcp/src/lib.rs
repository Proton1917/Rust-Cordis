#![forbid(unsafe_code)]
//! E4：`cordis.mcp@1.0` 桥接插件。
//!
//! 职责边界：
//! - 作为 MCP JSON-RPC 2.0 协议终结者，对外暴露标准 `POST /mcp`（支持 `initialize`、
//!   `notifications/initialized`、`ping`、`tools/list`、`tools/call`）；
//! - 对内通过 `Scoped` 的 `cordis.mcp@1.0` 服务接受任意语言插件动态注册 `cordis.mcp-tool@1.0` 工具；
//! - 工具注册句柄归属于调用方 scoped 视图，工具插件热替换时自动摘除旧句柄并接纳新实现，MCP 客户端无需重启。

use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use cordis_sdk::{builtin::DataDir, prelude::*};
use mcp_api::{Mcp, McpTool, ToolResult, ToolSpec};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json, value::RawValue};
use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::sync::oneshot;

mod sum;
use sum::RustSumTool;

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// 监听地址，默认 `127.0.0.1:0`（自动分配临时端口）。
    pub listen: String,
    /// 可选写出实际监听地址的文件路径（缺省写入实例数据目录 `listen.txt`）。
    pub listen_file: Option<PathBuf>,
    /// MCP 服务器对外声明名称。
    pub server_name: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            listen: "127.0.0.1:0".into(),
            listen_file: None,
            server_name: "rust-cordis-mcp".into(),
        }
    }
}

struct RegisteredTool {
    spec: ToolSpec,
    input_schema: Value,
    handler: Service<dyn McpTool>,
}

#[derive(Default)]
struct ToolRegistry {
    next_id: AtomicU64,
    /// 注册编号 -> 工具条目。
    by_id: Mutex<BTreeMap<u64, RegisteredTool>>,
}

impl ToolRegistry {
    fn register(&self, spec: ToolSpec, handler: Service<dyn McpTool>) -> Result<u64> {
        if spec.name.trim().is_empty() {
            return Err(Error::new(2, "MCP 工具名不能为空"));
        }
        let input_schema: Value = serde_json::from_str(&spec.input_schema_json)
            .map_err(|e| Error::new(2, format!("工具 {} 的 inputSchema 无效：{e}", spec.name)))?;
        if input_schema.get("type").and_then(Value::as_str) != Some("object") {
            return Err(Error::new(
                2,
                format!("工具 {} 的 inputSchema 需要对象类型", spec.name),
            ));
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        self.by_id.lock().unwrap().insert(
            id,
            RegisteredTool {
                spec,
                input_schema,
                handler,
            },
        );
        Ok(id)
    }

    fn unregister(&self, id: u64) {
        self.by_id.lock().unwrap().remove(&id);
    }

    fn unregister_all(&self, ids: &[u64]) {
        let mut map = self.by_id.lock().unwrap();
        for id in ids {
            map.remove(id);
        }
    }

    fn list<T>(&self, project: impl Fn(&RegisteredTool) -> T) -> Vec<T> {
        let map = self.by_id.lock().unwrap();
        let mut latest = BTreeMap::new();
        for entry in map.values() {
            latest.insert(&entry.spec.name, entry);
        }
        latest.into_values().map(project).collect()
    }

    fn lookup_handler(&self, name: &str) -> Option<Service<dyn McpTool>> {
        let map = self.by_id.lock().unwrap();
        // 按注册编号倒序选取同名工具的最新活跃注册，保障热替换期间零中断切换。
        map.values()
            .rev()
            .find(|entry| entry.spec.name == name)
            .map(|entry| entry.handler.clone())
    }
}

struct ScopedMcp {
    registry: Arc<ToolRegistry>,
    owned_ids: Mutex<Vec<u64>>,
}

impl Drop for ScopedMcp {
    fn drop(&mut self) {
        let ids = std::mem::take(&mut *self.owned_ids.lock().unwrap());
        if !ids.is_empty() {
            self.registry.unregister_all(&ids);
        }
    }
}

#[cordis_sdk::interface]
impl Mcp for ScopedMcp {
    async fn register_tool(&self, spec: ToolSpec, handler: Service<dyn McpTool>) -> Result<u64> {
        let id = self.registry.register(spec, handler)?;
        self.owned_ids.lock().unwrap().push(id);
        Ok(id)
    }

    async fn unregister_tool(&self, id: u64) -> Result<()> {
        let mut owned = self.owned_ids.lock().unwrap();
        if let Some(index) = owned.iter().position(|entry| *entry == id) {
            owned.swap_remove(index);
            drop(owned);
            self.registry.unregister(id);
        }
        Ok(())
    }

    fn list_tools(&self) -> Result<Vec<ToolSpec>> {
        Ok(self.registry.list(|tool| tool.spec.clone()))
    }

    async fn call_tool(&self, name: &str, arguments_json: &str) -> Result<ToolResult> {
        let handler = self
            .registry
            .lookup_handler(name)
            .ok_or_else(|| Error::new(3, format!("MCP 工具缺席：{name}")))?;
        handler.invoke(arguments_json).await
    }
}

#[derive(Clone)]
struct HttpState {
    registry: Arc<ToolRegistry>,
    server_name: String,
}

#[derive(Deserialize)]
struct JsonRpcRequest {
    jsonrpc: String,
    #[serde(default, deserialize_with = "present")]
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Box<RawValue>,
}

#[derive(Deserialize)]
struct ToolCallParams<'a> {
    name: String,
    #[serde(default, borrow, deserialize_with = "present")]
    arguments: Option<&'a RawValue>,
}

fn present<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    input: D,
) -> std::result::Result<Option<T>, D::Error> {
    T::deserialize(input).map(Some)
}

#[derive(Serialize)]
struct JsonRpcResponse {
    jsonrpc: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<Value>,
}

impl JsonRpcResponse {
    fn ok(id: Option<Value>, result: Value) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: Some(result),
            error: None,
        }
    }

    fn err(id: Option<Value>, code: i64, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: None,
            error: Some(json!({ "code": code, "message": message.into() })),
        }
    }
}

async fn handle_health(State(state): State<HttpState>) -> Json<Value> {
    let tools = state.registry.list(|_| ());
    Json(json!({
        "status": "ok",
        "server": state.server_name,
        "tools": tools.len(),
    }))
}

async fn handle_mcp(State(state): State<HttpState>, Json(req): Json<JsonRpcRequest>) -> Response {
    if req.jsonrpc != "2.0" {
        return (
            StatusCode::OK,
            Json(JsonRpcResponse::err(req.id, -32600, "jsonrpc must be 2.0")),
        )
            .into_response();
    }
    if req.id.is_none() {
        return StatusCode::ACCEPTED.into_response();
    }
    if req.id == Some(Value::Null) {
        return Json(JsonRpcResponse::err(req.id, -32600, "null request id")).into_response();
    }
    let response = match req.method.as_str() {
        "initialize" => JsonRpcResponse::ok(
            req.id,
            json!({
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {
                    "tools": {}
                },
                "serverInfo": {
                    "name": state.server_name,
                    "version": env!("CARGO_PKG_VERSION"),
                }
            }),
        ),
        "ping" => JsonRpcResponse::ok(req.id, json!({})),
        "tools/list" => {
            let tools = state.registry.list(|tool| {
                json!({
                    "name": tool.spec.name,
                    "description": tool.spec.description,
                    "inputSchema": tool.input_schema,
                })
            });
            JsonRpcResponse::ok(req.id, json!({ "tools": tools }))
        }
        "tools/call" => {
            let Ok(params) = serde_json::from_str::<ToolCallParams>(req.params.get()) else {
                return (
                    StatusCode::OK,
                    Json(JsonRpcResponse::err(req.id, -32602, "missing params.name")),
                )
                    .into_response();
            };
            let name = params.name;
            let arguments_json = params.arguments.map_or("{}", RawValue::get);
            match state.registry.lookup_handler(&name) {
                None => JsonRpcResponse::err(req.id, -32602, format!("unknown tool: {name}")),
                Some(handler) => match handler.invoke(arguments_json).await {
                    Ok(result) => JsonRpcResponse::ok(
                        req.id,
                        json!({
                            "content": [{
                                "type": "text",
                                "text": result.content_json,
                            }],
                            "isError": result.is_error,
                        }),
                    ),
                    Err(problem) => JsonRpcResponse::ok(
                        req.id,
                        json!({
                            "content": [{
                                "type": "text",
                                "text": problem.to_string(),
                            }],
                            "isError": true,
                        }),
                    ),
                },
            }
        }
        other => JsonRpcResponse::err(req.id, -32601, format!("method not found: {other}")),
    };
    Json(response).into_response()
}

pub struct McpServerComponent;

impl Component for McpServerComponent {
    const NAME: &'static str = "mcp-server";
    type Config = Config;

    fn inject() -> Inject {
        Inject::new().with::<dyn DataDir>()
    }

    fn provides() -> Provides {
        Provides::new().with::<dyn Mcp>()
    }

    async fn apply(ctx: Context, config: Config) -> Result<()> {
        let data_dir = ctx.data_dir()?;
        let registry = Arc::new(ToolRegistry::default());

        let listener = tokio::net::TcpListener::bind(&config.listen)
            .await
            .map_err(|e| Error::new(1, format!("绑定 MCP 监听地址 {} 失败：{e}", config.listen)))?;
        let bound_addr = listener
            .local_addr()
            .map_err(|e| Error::new(1, format!("读取 MCP 监听地址失败：{e}")))?;

        let listen_file = config
            .listen_file
            .clone()
            .unwrap_or_else(|| data_dir.join("listen.txt"));
        if let Some(parent) = listen_file.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| Error::new(1, format!("创建监听记录目录失败：{e}")))?;
        }
        fs::write(&listen_file, format!("{bound_addr}\n"))
            .map_err(|e| Error::new(1, format!("写入 MCP 监听地址失败：{e}")))?;

        let http_state = HttpState {
            registry: registry.clone(),
            server_name: config.server_name.clone(),
        };
        let router = Router::new()
            .route("/health", get(handle_health))
            .route("/mcp", post(handle_mcp))
            .with_state(http_state);

        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async move {
                    let _ = stop_rx.await;
                })
                .await;
        });

        let stop_cell = Mutex::new(Some((stop_tx, server_handle)));
        ctx.effect("mcp-http-server", move |scope| {
            scope.defer(move || {
                if let Some((tx, handle)) = stop_cell.lock().unwrap().take() {
                    let _ = tx.send(());
                    handle.abort();
                }
                Ok(())
            })
        })?;

        let base: Arc<dyn Mcp> = Arc::new(ScopedMcp {
            registry: registry.clone(),
            owned_ids: Mutex::new(Vec::new()),
        });
        ctx.provide_scoped::<dyn Mcp>(Scoped::new(base, move |_: cordis_sdk::CborValue| {
            Ok(Arc::new(ScopedMcp {
                registry: registry.clone(),
                owned_ids: Mutex::new(Vec::new()),
            }) as Arc<dyn Mcp>)
        }))
    }
}

/// 内置 Rust 工具示例组件：向 `cordis.mcp@1.0` 注册 `rust_sum` 工具，供演示与端到端验证使用。
pub struct RustMathToolComponent;

impl Component for RustMathToolComponent {
    const NAME: &'static str = "rust-math-tool";
    type Config = EmptyConfig;

    fn inject() -> Inject {
        Inject::new().with::<dyn Mcp>()
    }

    async fn apply(ctx: Context, _config: EmptyConfig) -> Result<()> {
        let mcp = ctx.get::<dyn Mcp>()?;
        let handler: Service<dyn McpTool> = ctx.service::<dyn McpTool>(Arc::new(RustSumTool))?;
        let id = mcp
            .register_tool(
                ToolSpec {
                    name: "rust_sum".into(),
                    description: "Add two integers natively in Rust".into(),
                    input_schema_json: json!({
                        "type": "object",
                        "properties": {
                            "a": { "type": "integer", "minimum": i64::MIN, "maximum": i64::MAX },
                            "b": { "type": "integer", "minimum": i64::MIN, "maximum": i64::MAX }
                        },
                        "required": ["a", "b"]
                    })
                    .to_string(),
                },
                handler,
            )
            .await?;
        ctx.effect("mcp-rust-sum-tool", move |scope| {
            scope.defer_async(move || async move {
                let _ = mcp.unregister_tool(id).await;
                Ok(())
            })
        })?;
        Ok(())
    }
}

cordis_sdk::export_plugin!(
    name = "mcp",
    version = env!("CARGO_PKG_VERSION"),
    components = [McpServerComponent, RustMathToolComponent]
);

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn sum_preserves_integer_values_through_mcp_arguments() {
        for (params, expected) in [
            (
                r#"{"name":"rust_sum","arguments":{"a":19.0,"b":2.3e1}}"#,
                Some(42_i128),
            ),
            (
                r#"{"name":"rust_sum","arguments":{"a":9007199254740993.0,"b":1}}"#,
                Some(9007199254740994),
            ),
            (
                r#"{"name":"rust_sum","arguments":{"a":-9223372036854775808,"b":-1}}"#,
                Some(-9223372036854775809),
            ),
            (r#"{"name":"rust_sum","arguments":{"a":19}}"#, None),
            (
                r#"{"name":"rust_sum","arguments":{"a":19.000000000000000001,"b":23}}"#,
                None,
            ),
        ] {
            let call: ToolCallParams = serde_json::from_str(params).unwrap();
            let result = RustSumTool.invoke(call.arguments.unwrap().get()).await;
            match expected {
                Some(sum) => {
                    #[derive(Deserialize)]
                    struct Output {
                        sum: i128,
                    }
                    let output: Output =
                        serde_json::from_str(&result.unwrap().content_json).unwrap();
                    assert_eq!(output.sum, sum, "{params}");
                }
                None => assert_eq!(result.unwrap_err().code(), 2, "{params}"),
            }
        }
    }

    #[test]
    fn json_rpc_response_serializes_cleanly() {
        let ok = JsonRpcResponse::ok(Some(json!(1)), json!({"ok": true}));
        let text = serde_json::to_string(&ok).unwrap();
        assert!(text.contains("\"jsonrpc\":\"2.0\""));
        assert!(!text.contains("\"error\""));
    }
}
