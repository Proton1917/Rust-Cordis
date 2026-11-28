# Rust-cordis 跨语言公共生态标杆 Demo

本示例用**一份 `cordis.toml`** 同时装配 4 类运行形态，完整演示 **热替换不丢状态、跨语言双向互调、标准 MCP Server 暴露与进程崩溃自愈**：

- **Rust 原生插件（ABI 1.2 共享宿主）：** `kv-mem`（`kv@1.0`）、`cordis-mcp`（`cordis.mcp@1.0` + `rust_sum` 工具）、`cordis-jobs`（`cordis.jobs@1.0` 长任务队列）、`cordis-storage`（`cordis.storage@1.0` 强隔离存储）、`cordis-http`（`cordis.http@1.0`）
- **Python AI/数据处理插件（UP/1 进程，支持崩溃自愈）：** 注册 MCP 工具 `py_summarize`，调用 Rust `kv@1.0` 与 `cordis.jobs@1.0`
- **原版 JS `cordis` 兼容插件（`cordis-compat-node` 宿主）：** 原样使用 `import { Service } from "cordis"`，通过 `ctx.kv` 读写 Rust KV，并在 Rust `kv-mem` 热替换为 Python `kv-py` 时自动重绑、状态零丢失
- **Web 面板入口：** 由 `cordis-http` 提供独立页面与健康探针

## 一分钟复现（macOS / Windows / Linux 通用）

在仓库根目录执行：

```bash
conda run -n base python examples/ecosystem-showcase/run_showcase.py
```

Windows PowerShell：

```powershell
python examples/ecosystem-showcase/run_showcase.py
```

脚本会自动构建所需原生组件、生成当次运行的 `cordis.toml`、启动真实 `cordis` 核心并依次验证：
1. Rust + Python + 原版 JS + HTTP 全部实例达到 `active`；
2. 经标准 MCP JSON-RPC 2.0 端点调用 `rust_sum` 与 `py_summarize` 工具；
3. 经 `cordis-http` 访问 Web 入口；
4. 运行中把 Rust `kv-mem` 热替换为 Python `kv-py`，确认原版 JS 插件自动重绑并无损读回原值；
5. 故意终止 Python 工具进程，确认核心按 `[restart]` 策略自动拉起并恢复 MCP 工具调用；
6. 有序退出并清理临时目录。
