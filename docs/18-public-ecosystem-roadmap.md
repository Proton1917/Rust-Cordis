# 公共生态架构与实施计划

这份文档说明 Rust-cordis 在 macOS Apple Silicon、Windows x86_64 MSVC 和 Linux x86_64 跑通之后，怎么把分发、插件安装、原版 JS 兼容和常用公共接口分四个阶段（E1–E4）做起来。

相关文档：[组件模型](00-strategy.md) · [版本与状态](PROGRESS.md) · [上游行为对照](04-conformance.md) · [原版 Cordis 参照范围](17-upstream-ecosystem-compat.md) · [ADR-0050 兼容宿主提案](adr/0050-upstream-compat-host.md) · [第一性原理技能](../skills/cordis-first-principles/SKILL.md)

## 设计原则

所有新增功能都遵守同一条分工：**极简通用内核 + 一切皆插件 + 时空可组合性**。

- **核心保持小而稳：** `crates/cordis`、`crates/cordis-supervisor`、`crates/cordis-runtime` 只管组件实例、依赖绑定、效应清理、检查点恢复、进程监管和 `cordis.manage@2` 管理调用。核心不内置下载器、包管理器、JS/Python 解释器或业务协议。
- **扩展能力全做成插件：** 远端下载安装、MCP 服务桥接、LLM / 作业队列 / 隔离存储都作为独立插件运行；原版 JS `cordis` 插件放到独立的 Node 进程宿主里，经 UP/1 接入核心。
- **跨边界只用带版本的接口：** 插件之间、语言之间、宿主之间都用带版本的 WIT 接口和状态格式沟通；同宿主原生插件走 ABI 1.2，跨进程走 UP/1。

## 整体结构

```mermaid
flowchart TB
    subgraph DIST["分发与安装 (E1 / E2)"]
        REL["GitHub Releases 三端压缩包\nmacOS arm64 / Windows x64 / Linux x64"]
        PKGS["公开 SDK 包\ncrates.io / npm / PyPI"]
        REG["插件索引与安装器插件\ncordis-registry/v1 + installer"]
    end

    subgraph STD["常用标准 WIT 接口与参考插件 (E4)"]
        BUILTIN["已有接口\nkv@1 / http@1 / secrets@1 / byte-stream@1 / window@1 / manage@2"]
        ECO["新增接口\nmcp@1 / llm@1 / jobs@1 / storage@1"]
    end

    subgraph HOSTS["多语言宿主 (E3)"]
        NATIVE["cordis-host\nRust 原生 .dylib / .dll / .so (ABI 1.2)"]
        SCRIPT["进程插件\nPython SDK / TypeScript SDK (UP/1)"]
        WEB["网页组件\ncordis-web (WebSocket / UP/1)"]
        COMPAT["cordis-compat-node (ADR-0050)\n原版 JS cordis 兼容宿主 (UP/1)"]
    end

    subgraph CORE["核心运行时"]
        KERNEL["cordis 内核 + cordis-supervisor + cordis-runtime\nContext / 反应式依赖 / LIFO 清理 / 热替换与回滚 / 检查点"]
    end

    REL --> CORE
    PKGS --> HOSTS
    REG -- "cordis.manage@2 (install/add/replace/rollback)" --> CORE
    BUILTIN --> HOSTS
    ECO --> HOSTS
    NATIVE <-- "UP/1 + ABI 1.2" --> CORE
    SCRIPT <-- "UP/1" --> CORE
    WEB <-- "UP/1 via http" --> CORE
    COMPAT <-- "UP/1 生命周期与服务桥" --> CORE
```

## 四个阶段（E1 → E4）

```mermaid
flowchart LR
    E1["E1 三端自动构建与安装\nCI + 发版脚本 + 一键安装 + SDK 元数据"]
    E2["E2 插件索引与 installer\ncordis-registry/v1 + 远端热插拔"]
    E3["E3 原版 JS 兼容宿主\ncordis-compat-node (C1→C3)"]
    E4["E4 公共 WIT 接口与综合示例\nmcp@1 / llm@1 / jobs@1 / storage@1"]

    E1 --> E2
    E1 --> E3
    E2 --> E4
    E3 --> E4
```

E1 做完后，E2 和 E3 互不依赖，可以按顺序做，也可以并行；E4 把前面的能力串进同一个跨语言示例。

---

### E1：三端自动构建、发版与安装脚本

**目标：** 开发者在 macOS、Windows、Linux 上一分钟内装好命令行工具并跑起第一个项目。

| 项目 | 交付内容 | 位置 |
|---|---|---|
| 三端自动测试 CI | GitHub Actions 覆盖 macOS arm64、Windows x86_64 MSVC、Linux x86_64：格式检查、Clippy 零警告、Rust 单元测试、Python/TS SDK 测试、路径重映射 Release 构建与本机路径检查 | `.github/workflows/` |
| 三端发行压缩包 | 推 Tag 自动打包 `cordis`、`cordis-host`、`cordis-dev` 和常用插件（`http`、`kv-mem`、`secrets`、`console-log`、`watch`、`window`），附带 SHA-256 校验文件 | `tools/release.py`、GitHub Releases |
| 安装脚本 | Unix `install.sh` 与 Windows `install.ps1`，按系统下载压缩包、校验 SHA-256 并安装到用户目录 | `scripts/` |
| SDK 公共包准备 | 补齐 `cordis-sdk`、`cordis-abi`、`cordis-types`、`cordis-sdk-macros`、`cordis-contract`、npm 与 PyPI 的发布元数据；`cordis new` 支持 `--sdk-registry` | `crates/cordis-sdk/`、`sdks/`、`crates/cordis-dev/` |

**验收条件：**
1. 三端 CI 全部通过，发行包里的二进制不含构建机路径和用户名。
2. 在干净目录跑安装脚本，60 秒内走完 `cordis new` → `cordis new-plugin` → `cordis run` → `cordis status` → `cordis pack`。

---

### E2：插件索引格式与 `installer` 插件

**目标：** 通过配置或服务调用自动拉取远端插件、校验哈希并热插进运行中的系统，核心本身不加网络依赖。

| 项目 | 交付内容 | 位置 |
|---|---|---|
| `cordis-registry/v1` 索引格式 | 定义 JSON/TOML 索引结构：插件名、版本、各平台 URL 和 SHA-256、兼容的核心/ABI 版本、接口声明与可选验证凭据 | `docs/19-registry-v1.md`、`crates/cordis-types/` |
| `installer` 插件 | 独立原生插件（持有 `cordis.manage@2` 的 `install`/`add`/`remove`/`replace`/`rollback` 授权），提供 `cordis.installer@1.0` 服务，负责下载、校验、缓存并调用核心完成热插拔 | `plugins/installer-api/`、`plugins/installer/` |
| 离线缓存与回滚 | 下载或哈希校验失败直接返回，不动当前运行态；插件加载失败由核心自动回滚回旧版本；支持配置镜像源 | `plugins/installer/` |

**验收条件：**
1. `crates/cordis` 和 `crates/cordis-runtime` 不新增网络或 HTTP 依赖。
2. 对运行中的部署依次执行「安装远端 v1 → 升级到 v2 → 故意喂错哈希被拦下 → 安装会启动失败的 v3 触发自动回滚回 v2 → 卸载」，全程核心不停，无关插件纪元不变。

---

### E3：原版 JS `cordis` 兼容宿主（`cordis-compat-node`）

**目标：** 让原本按 `import { Context, Service } from 'cordis'` 写的 JS/TS 插件可以直接挂进 `cordis.toml`，和 Rust/Python 插件共用生命周期和互相调用。

分三步推进：

| 阶段 | 内容 | 验收条件 |
|---|---|---|
| **C1：基本兼容** | 独立 Node 进程宿主 `cordis-compat-node` 经 UP/1 连上核心，提供原版 `Context`、`Service`、`ctx.plugin`、`ctx.inject`、`ctx.provide`、`ctx.effect`、`ctx.on`/`ctx.emit`、`ctx.isolate`/`ctx.intercept`，生命周期由 Rust 核心管理 | 写 3 个原版 `import { Context, Service } from 'cordis'` 风格插件写进 `cordis.toml`；`cordis status` 正确显示状态，撤掉依赖时 JS 效应按逆序清理 |
| **C2：三语言互调** | 把 Rust/Python 服务投影成 `ctx.<service>` 异步代理；把 JS `provide` 的服务经 UP/1 暴露给 Rust/Python 调用 | 一份 `cordis.toml` 同时跑 Rust `kv-mem` + Python 插件 + 原版 JS 插件，完成三向互调，并在替换 KV 提供方后 JS 自动重连且不丢数据 |
| **C3：边界说明** | 测试常见上游模式和解耦模块，整理公开支持边界清单 | 写出清晰的兼容表：明确同 Node 进程内支持的同步 JS 写法（闭包、Proxy、同步 `waterfall next()`）与跨进程异步边界 |

**明确不做的事：**
- 不在 Rust 核心里嵌 V8、QuickJS 或 N-API；
- 不承诺零改动直接托管上游紧耦合私有包集合；目标是让遵守 `cordis` 插件写法的独立 JS 模块顺利接入。

---

### E4：常用 WIT 接口与综合示例

**目标：** 提供一套跨语言常用的标准接口和一个一眼看懂的综合示例。

| 项目 | 交付内容 | 位置 |
|---|---|---|
| `mcp@1` 桥接插件 | 把运行中插件注册的工具暴露成标准 MCP JSON-RPC 2.0 服务，方便直接接 Claude Code、Codex 等客户端 | `plugins/mcp-api/`、`plugins/mcp/` |
| 公共 WIT 接口与参考插件 | `llm@1`（同步补全 + `byte-stream@1` 流式输出）、`jobs@1`（长任务队列，避免 30s 超时）、`storage@1`（按 `caller(metadata)` 隔离的命名空间存储）及各自参考实现 | `interfaces/`、`plugins/` |
| 跨语言综合示例 | 一份 `cordis.toml` 同时跑 Rust 原生插件 + Python 插件 + 原版 JS 兼容插件 + HTTP 入口，演示热替换保状态和进程崩溃自动拉起 | `examples/ecosystem-showcase/` |
| 开发者文档 | 安装上手、选语言与接口规范、发布到索引以及三端常见问题排查 | `docs/21-contributor-ecosystem-guide.md`、`README.md` |

**验收条件：**
1. 真实 MCP 客户端调用 `Rust-cordis` 里的 Rust 和 Python 工具，把 Python 工具热替换成新版本后，MCP 客户端不用重启就能调到新版本。
2. 综合示例在 macOS 和 Windows 真机都能跑通。

## 每个阶段的检查要求

1. **动工前先跑 Lean 4 证明检查：** 执行 `conda run -n base python tools/verify_semantics.py --evidence target/formal-semantics.json`，确认当前基线全部通过再改代码。
2. **三端保持全绿：** macOS、Windows、Linux 都要通过 `cargo clippy --workspace --all-targets -- -D warnings`、Rust 测试和 Python/TS SDK 测试。
3. **收尾复验：** 合并前再跑一次 `tools/verify_semantics.py` 和 `tools/conformance_run.py`（174 项上游行为核对），确认没有回归。
4. **保持代码简洁：** 不加多余的文本脱敏或重复封装；安全边界留在文件权限/ACL、`caller(metadata)` 和协议预算这些真正掌握事实的地方。
5. **同步文档与索引：** 有新用法时更新 [cordis-first-principles](../skills/cordis-first-principles/SKILL.md) 并对齐 AOCI 索引。
