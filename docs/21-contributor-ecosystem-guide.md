# 公共生态开发者与贡献者指南

本文档面向在 Rust-cordis 公共生态中编写插件、设计 WIT 契约、发布到 `cordis-registry/v1` 索引以及在 macOS / Linux / Windows 三端排障的外部开发者。

## 1. 一分钟安装工具链

macOS Apple Silicon / Linux x86_64：

```sh
curl -fsSL https://raw.githubusercontent.com/Proton1917/Rust-Cordis/main/scripts/install.sh | sh
```

Windows PowerShell（x86_64）：

```powershell
irm https://raw.githubusercontent.com/Proton1917/Rust-Cordis/main/scripts/install.ps1 | iex
```

验证安装并初始化工程：

```sh
cordis version
cordis new my-app
cd my-app
cordis new-plugin hello --rust
cargo build --target-dir target
cordis run
```

## 2. 选择插件开发形态

| 语言 / 形态 | 适用场景 | 入口文档 |
|---|---|---|
| Rust 原生插件（ABI 1.2） | 高频本地调用、低延迟核心组件 | [使用指南](guide.md) · `cordis new-plugin foo --rust` |
| Python 进程插件（UP/1） | AI/数据处理、脚本自动化 | [Python SDK](../sdks/python/README.md) · `cordis new-plugin foo --python` |
| TypeScript 进程插件（UP/1） | Node 生态服务、API 桥接 | [TypeScript SDK](../sdks/typescript/cordis-sdk/README.md) · `cordis new-plugin foo --ts` |
| 原版 JS `cordis` 插件 | 存量 `import { Context, Service } from 'cordis'` 模块 | [兼容宿主](../hosts/cordis-compat-node/README.md) · [支持矩阵](20-js-compat-matrix.md) |
| 浏览器前端插件 | 独立页面与全栈交互面板 | [网页 SDK](../sdks/typescript/cordis-web/README.md) · `cordis new-plugin foo --web` |

## 3. 公共标准 WIT 接口套件与设计规范

跨语言、跨插件交互只通过带版本的 WIT 契约：

| 接口 | WIT 位置 | 参考实现 | 设计要点 |
|---|---|---|---|
| `cordis.installer@1.0` | `plugins/installer-api/wit/installer.wit` | `plugins/installer/` | 远端拉取、SHA-256 校验、离线缓存、调用 `cordis.manage@2` |
| `cordis.mcp@1.0` | `plugins/mcp-api/wit/mcp.wit` | `plugins/mcp/` | 动态暴露工具为标准 MCP Server，工具热替换无需重启客户端 |
| `cordis.llm@1.0` | `interfaces/llm/llm.wit` | `plugins/llm-mock/` | 文本补全与经 `cordis.byte-stream@1.0` 的流式分块输出 |
| `cordis.jobs@1.0` | `interfaces/jobs/jobs.wit` | `plugins/jobs/` | 提交-轮询-取消长任务队列，消除 30 秒调用超时 |
| `cordis.storage@1.0` | `interfaces/storage/storage.wit` | `plugins/storage/` | 按 `caller(metadata)` 强隔离的命名空间存储 |

**WIT 接口演进红线：**
- 次版本（`1.0` → `1.1`）仅追加方法与带缺省值的字段，不破坏已有调用方；
- 破坏性修改必须发布新主版本（`@2.0`）；
- 严禁以接口参数自报调用方身份，授权与隔离一律读取核心提供的 `caller(metadata)`；
- 大于数 MB 的流式载荷走 `cordis.byte-stream@1.0` 资源对象，避免塞入单次 UP/1 值树。

使用 `cordis idl gen <file.wit> --lang rust|python-sdk|ts-sdk` 可直接生成三语言强类型绑定。

## 4. 发布到 `cordis-registry/v1` 索引

1. 使用路径重映射构建产物（原生动态库或含 `cordis-plugin.toml` 的 `.tar.gz` 归档）；
2. 计算产物的 64 位小写十六进制 SHA-256 摘要与字节数；
3. 按 [cordis-registry/v1 规范](19-registry-v1.md) 登记 `name`、`version`、`requires_core`、`requires_abi`、`artifacts`（`aarch64-apple-darwin` / `x86_64-unknown-linux-gnu` / `x86_64-pc-windows-msvc` / `any`）；
4. 部署者在 `cordis.toml` 启用 `cordis-installer` 并配置 `registries` 与可选内网 `mirrors`，通过 `cordis.installer@1.0` 执行 `sync` → `install` → `upgrade` → `rollback` → `uninstall`。

## 5. 三端常见排障

- **macOS：** 使用 `cordis pack` 时确保项目位于 `$HOME` 内且未硬编码本机路径；动态库需由 `codesign --sign -` 签署。
- **Windows：**
  - Python/Node 进程插件须保持 `stdout` 专供 UP/1 协议，日志输出到 `stderr`；
  - `secrets` 文件须由当前用户拥有且 NTFS DACL 拒绝非授权主体；
  - 替换中的 `.dll` 由核心采用独立锁文件与延迟回收机制管理，无需手工删除缓存目录。
- **Linux：**
  - 构建桌面 `cordis-window` 需安装 `libgtk-3-dev`、`libwebkit2gtk-4.1-dev`、`libayatana-appindicator3-dev`；
  - 无图形服务器可使用 `tools/release.py --no-window` 装配纯后端发行包。
