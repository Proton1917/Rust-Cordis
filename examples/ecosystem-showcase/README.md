# 跨语言综合示例

这个示例用**一份 `cordis.toml`** 同时跑起四种插件形态，直观演示热替换保状态、跨语言互调、MCP 工具暴露和进程崩溃自动拉起：

- **Rust 原生插件（ABI 1.2）：** `kv-mem`（`kv@1.0`）、`cordis-mcp`（MCP 服务和 `rust_sum` 工具）、`cordis-jobs`（长任务队列）、`cordis-storage`（调用方隔离存储）、`cordis-http`（HTTP 服务）
- **Python 进程插件（UP/1）：** 注册 MCP 工具 `py_summarize`，调用 `cordis.jobs@1.0`，配置了崩溃自动重启
- **原版 JS `cordis` 插件（`cordis-compat-node`）：** 直接用 `import { Service } from "cordis"` 写法，经 `ctx.kv` 读写 KV，底层 KV 换实现时自动重连
- **HTTP 入口：** 由 `cordis-http` 提供监听与健康检查

## 运行方式（macOS / Windows / Linux 通用）

在仓库根目录运行：

```bash
conda run -n base python examples/ecosystem-showcase/run_showcase.py
```

Windows PowerShell：

```powershell
python examples/ecosystem-showcase/run_showcase.py
```

脚本会自动编译所需插件、生成临时 `cordis.toml`、拉起真实的 `cordis` 进程，然后依次跑完以下检查：
1. 确认 Rust、Python、原版 JS 和 HTTP 实例都正常启动；
2. 用标准 MCP JSON-RPC 2.0 请求调用 `rust_sum` 和 `py_summarize`；
3. 把底层的 Rust `kv-mem` 热替换成 Python `kv-py`，确认原版 JS 插件自动重连并读回之前写入的值；
4. 强杀 Python 工具进程，确认核心按 `[restart]` 配置把它自动拉起并恢复工具调用；
5. 正常退出并删掉临时目录。
