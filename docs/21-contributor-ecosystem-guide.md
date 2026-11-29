# 开发者与贡献者指南

这份指南介绍怎么安装 Rust-cordis、选哪种语言写插件、怎么使用公共 WIT 接口、怎么把插件写进 `cordis-registry/v1` 索引，以及三个平台常见问题的排查方法。

## 1. 安装命令行工具

macOS Apple Silicon / Linux x86_64：

```sh
curl -fsSL https://raw.githubusercontent.com/Proton1917/Rust-Cordis/main/scripts/install.sh | sh
```

Windows PowerShell（x86_64）：

```powershell
irm https://raw.githubusercontent.com/Proton1917/Rust-Cordis/main/scripts/install.ps1 | iex
```

装完之后新建并跑一个示例项目：

```sh
cordis version
cordis new my-app
cd my-app
cordis new-plugin hello --rust
cargo build --target-dir target
cordis run
```

## 2. 选哪种方式写插件

| 写法 | 适合的场景 | 文档与命令 |
|---|---|---|
| Rust 原生插件（ABI 1.2） | 高频调用、追求低延迟 | [使用指南](guide.md) · `cordis new-plugin foo --rust` |
| Python 进程插件（UP/1） | AI、数据处理、脚本工具 | [Python SDK](../sdks/python/README.md) · `cordis new-plugin foo --python` |
| TypeScript 进程插件（UP/1） | Node 生态服务与外部接口 | [TypeScript SDK](../sdks/typescript/cordis-sdk/README.md) · `cordis new-plugin foo --ts` |
| 原版 JS `cordis` 插件 | 已有 `import { Context, Service } from 'cordis'` 代码 | [兼容宿主](../hosts/cordis-compat-node/README.md) · [支持范围](20-js-compat-matrix.md) |
| 网页插件 | 浏览器页面与前后端配合 | [网页 SDK](../sdks/typescript/cordis-web/README.md) · `cordis new-plugin foo --web` |

## 3. 常用标准 WIT 接口

跨语言、跨插件交互统一用带版本的 WIT 接口：

| 接口 | WIT 文件 | 参考实现 | 用途 |
|---|---|---|---|
| `cordis.installer@1.0` | `plugins/installer-api/wit/installer.wit` | `plugins/installer/` | 同步索引、校验下载并调用 `cordis.manage@2` 热插拔插件 |
| `cordis.mcp@1.0` | `plugins/mcp-api/wit/mcp.wit` | `plugins/mcp/` | 把插件工具暴露成标准 MCP Server，热换工具不用重启客户端 |
| `cordis.llm@1.0` | `interfaces/llm/llm.wit` | `plugins/llm-mock/` | 文本补全与经 `cordis.byte-stream@1.0` 的流式分块输出 |
| `cordis.jobs@1.0` | `interfaces/jobs/jobs.wit` | `plugins/jobs/` | 提交、查询、取消长任务，避免碰到 30 秒单次调用超时 |
| `cordis.storage@1.0` | `interfaces/storage/storage.wit` | `plugins/storage/` | 按 `caller(metadata)` 隔离的命名空间持久化键值存储 |

写新接口时注意几件事：
- 次版本（`1.0` → `1.1`）只追加方法和带默认值的字段，不要破坏老调用方；
- 不兼容改动直接升主版本（`@2.0`）；
- 身份和权限一律从核心给的 `caller(metadata)` 读取，不要让调用方在参数里自报名字；
- 大块流式数据走 `cordis.byte-stream@1.0`，不要塞进单次 RPC 值树。

用 `cordis idl gen <file.wit> --lang rust|python-sdk|ts-sdk` 可以直接生成三种语言的绑定代码。

## 4. 发布到 `cordis-registry/v1` 索引

1. 用路径重映射把插件打成动态库或含 `cordis-plugin.toml` 的 `.tar.gz` 压缩包；
2. 算出文件的 64 位小写 SHA-256 和字节大小；
3. 按 [cordis-registry/v1 格式](19-registry-v1.md) 写进索引（填好 `name`、`version`、`requires_core`、`requires_abi` 和对应平台的 `artifacts`）；
4. 在 `cordis.toml` 里启用 `cordis-installer`，配好 `registries`（需要时加 `mirrors`），就可以通过 `cordis.installer@1.0` 做 `sync`、`install`、`upgrade`、`rollback`、`uninstall`。

## 5. 三端常见问题

- **macOS：** 用 `cordis pack` 打包时，项目放在 `$HOME` 下可以避免链接器写入跨根相对路径；动态库需通过 `codesign --sign -` 签名。
- **Windows：**
  - Python 和 Node 进程插件的 `stdout` 专给 UP/1 协议用，普通日志要打到 `stderr`；
  - `secrets` 文件必须归当前用户所有，且 NTFS DACL 不能给其他用户放权；
  - 热替换中的 `.dll` 由核心自动延迟回收，不需要手动删缓存目录。
- **Linux：**
  - 编译桌面窗口插件 `cordis-window` 需要安装 `libgtk-3-dev`、`libwebkit2gtk-4.1-dev`、`libayatana-appindicator3-dev`；
  - 无桌面环境的服务器可以用 `tools/release.py --no-window` 打包。
