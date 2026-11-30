# 跨语言综合示例

这个示例用**一份 `cordis.toml`** 同时跑起四种插件形态，直观演示热替换保状态、跨语言互调、MCP 工具暴露和进程崩溃自动拉起：

- **Rust 原生插件（ABI 1.2）：** `kv-mem`（`kv@1.0`）、`cordis-mcp`（MCP 服务和 `rust_sum` 工具）、`cordis-jobs`（长任务队列）、`cordis-storage`（调用方隔离存储）、`cordis-http`（HTTP 服务）
- **Python 进程插件（UP/1）：** 注册 MCP 工具 `py_summarize`，调用 `cordis.jobs@1.0`，配置了崩溃自动重启
- **原版 JS `cordis` 插件（`cordis-compat-node`）：** 直接用 `import { Service } from "cordis"` 写法，经 `ctx.kv` 读写 KV，底层 KV 换实现时自动重连
- **HTTP 入口：** 由 `cordis-http` 提供浏览器页面，MCP 工具通过 MCP 插件自己的监听地址调用

## 运行方式（macOS / Windows / Linux 通用）

在仓库根目录安装示例依赖。JavaScript 兼容宿主使用编译后的 TypeScript SDK，Python 进程插件使用 cbor2。下列命令使用 Python 3.11 或更新版本和 Node 22 或更新版本。

```sh
python -m pip install -r sdks/python/requirements.txt
npm ci --ignore-scripts --prefix sdks/typescript
npm run build --workspace cordis-sdk --prefix sdks/typescript
```

在安装这些依赖的 Python 环境中运行：

```bash
python examples/ecosystem-showcase/run_showcase.py
```

脚本会自动编译所需插件、生成临时 `cordis.toml`、拉起真实的 `cordis` 进程，然后依次跑完以下检查：
1. 确认 Rust、Python、原版 JS 和 HTTP 实例都正常启动；
2. 通过 MCP 调用 `rust_sum` 和 `py_summarize`，从 Rust 作业队列取回词数；
3. 把底层的 Rust `kv-mem` 热替换成 Python `kv-py`，确认原版 JS 插件自动重连并读回之前写入的值；
4. 强杀 Python 工具进程，确认核心按 `[restart]` 配置把它自动拉起并恢复工具调用；
5. 从 HTTP 插件的实际监听地址读取浏览器页面，然后退出并清理临时目录。
