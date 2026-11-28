# 公共生态架构与实施计划图

本文档承接已验证的跨平台底座（macOS Apple Silicon、Windows x86_64 MSVC、Linux Ubuntu CI），规划将 Rust-cordis 建设为开放的多语言公共插件生态的架构边界、四阶段里程碑（E1–E4）与验收判据。

关联基线：[组件模型](00-strategy.md) · [版本与设计状态](PROGRESS.md) · [上游行为对照](04-conformance.md) · [原版 Cordis 参照范围](17-upstream-ecosystem-compat.md) · [ADR-0050 兼容宿主提案](adr/0050-upstream-compat-host.md) · [第一性原理技能](../skills/cordis-first-principles/SKILL.md)

## 范式边界与核心原则

公共生态的全部能力严格服从 Rust-cordis 第一性原理：**极简通用内核 + 一切皆插件 + 时空可组合性**。

- **核心零膨胀：** `crates/cordis`、`crates/cordis-supervisor`、`crates/cordis-runtime` 只负责组件实例、依赖绑定、效应回收、检查点恢复、进程监管与 `cordis.manage@2` 事务；核心绝不内置网络下载器、包管理器、JS/Python 引擎或特定业务协议。
- **生态能力皆插件：** 远端插件拉取与安装、MCP 桥接、标准业务服务（LLM/作业/存储）全部作为独立插件运行；原版 JS `cordis` 兼容作为独立 Node 宿主进程接入 UP/1。
- **跨界只靠带版本契约：** 跨插件、跨语言与跨宿主交互一律使用带版本的 WIT 契约与状态模式；共享原生宿主沿用 ABI 1.2，跨进程沿用 UP/1。

## 公共生态全景架构图

```mermaid
flowchart TB
    subgraph DIST["分发与开发者入口 (E1 / E2)"]
        REL["GitHub Releases 三端发行包\nmacOS arm64 / Windows x64 / Linux x64"]
        PKGS["官方 SDK 包源\ncrates.io / npm / PyPI"]
        REG["插件索引与安装器插件\ncordis-registry/v1 + installer"]
    end

    subgraph STD["公共标准 WIT 契约与官方插件 (E4)"]
        BUILTIN["已有基础契约\nkv@1 / http@1 / secrets@1 / byte-stream@1 / window@1 / manage@2"]
        ECO["新增公共生态契约\nmcp@1 / llm@1 / jobs@1 / storage@1"]
    end

    subgraph HOSTS["多语言执行宿主层 (E3)"]
        NATIVE["cordis-host\nRust 原生 .dylib / .dll / .so (ABI 1.2)"]
        SCRIPT["进程插件\nPython SDK / TypeScript SDK (UP/1)"]
        WEB["网页组件\ncordis-web (WebSocket / UP/1)"]
        COMPAT["cordis-compat-node (ADR-0050)\n原版 JS cordis 兼容宿主 (UP/1)"]
    end

    subgraph CORE["极简通用核心层 (稳定基线)"]
        KERNEL["cordis 内核 + cordis-supervisor + cordis-runtime\nContext / 反应式依赖 / LIFO 效应 / 热替换回滚 / 检查点"]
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

## 实施路线图（E1 → E4）

```mermaid
flowchart LR
    E1["E1 三端发版与安装基建\nCI 三端产物 + 一键安装 + SDK 发包"]
    E2["E2 分发规范与安装器插件\ncordis-registry/v1 + 热插拔拉取"]
    E3["E3 原版 JS 兼容宿主\ncordis-compat-node (C1→C3)"]
    E4["E4 公共标准契约与标杆 Demo\nmcp@1 / llm@1 / jobs@1 / 跨语言示例"]

    E1 --> E2
    E1 --> E3
    E2 --> E4
    E3 --> E4
```

> 说明：E1 完成后，E2（插件分发）与 E3（原版 JS 兼容宿主）相互解耦，可以按优先级先后推进或并行实施；E4 将二者汇合为面向外部开发者的完整公共生态体验。

## 分阶段详细计划与验收判据

### E1：三端自动发版与零门槛安装基建

**目标：** 让外部开发者在 macOS、Windows、Linux 任一平台 1 分钟内安装工具链并跑通第一个多语言项目。

| 工作项 | 具体交付 | 所属位置 |
|---|---|---|
| 三端自动构建与校验 CI | GitHub Actions 覆盖 macOS arm64、Windows x86_64 MSVC、Linux x86_64：Clippy 零警告、全量单元测试、Python/TS SDK 测试、路径重映射 Release 构建与隐私路径零命中校验 | `.github/workflows/` |
| 三端官方发行包 | Tag 触发自动产出 `cordis` + `cordis-host` + `cordis-dev` + 官方基础插件（`http`、`kv-mem`、`secrets`、`console-log`、`watch`）及 SHA-256 校验清单 | `tools/release.py`、GitHub Releases |
| 一行安装脚本 | 提供 Unix `install.sh` 与 Windows `install.ps1`，按平台下载校验并安装至用户 `PATH` | `scripts/` 或 `tools/` |
| 官方 SDK 公共包发布 | 将 `cordis-sdk` / `cordis-abi` / `cordis-types` / `cordis-contract` 准备发布到 crates.io，TS SDK 发布到 npm，Python SDK 发布到 PyPI；`cordis new` 默认使用发布版本 | `crates/cordis-sdk/`、`sdks/`、`crates/cordis-dev/` |

**E1 验收标准：**
1. 三端 CI 全部绿灯，Windows 与 macOS 发行包经完整字节隐私路径检查（0 命中）。
2. 在未克隆本仓库的干净目录，经安装脚本安装后 60 秒内完成 `cordis new` → `cordis new-plugin` → `cordis run` → `cordis status` → `cordis pack`。

---

### E2：插件分发规范与 `installer` 插件（声明即拉取热插拔）

**目标：** 实现“声明需要什么插件，就能自动下载校验并热插进系统”，且保持核心零网络依赖。

| 工作项 | 具体交付 | 所属位置 |
|---|---|---|
| 分发清单规格 `cordis-registry/v1` | 定义插件索引 JSON/TOML 模式：逻辑名、语义版本、三端产物 URL 与 SHA-256、兼容核心/ABI 版本范围、依赖接口列表与可选契约验证凭据 | `docs/reference/`、`crates/cordis-types/` |
| `installer` / `registry` 插件 | 独立插件（持有 `cordis.manage@2` 的 `install`、`add`、`remove`、`replace`、`rollback` 授权），提供版本化服务 `cordis.installer@1.0`，负责下载、哈希校验、落盘到私有数据目录并调用核心管理接口完成原子热插拔 | `plugins/installer/` |
| 离线缓存与回滚闭环 | 下载失败不污染运行态；替换失败依赖核心自动回滚至原已确认引用；支持内网镜像源配置 | `plugins/installer/` |

**E2 验收标准：**
1. 核心（`crates/cordis`、`crates/cordis-runtime`）无任何新增网络/HTTP 依赖。
2. 对正在运行的部署下发“安装远端测试插件 → 升级到 v2 → 故意装坏包触发自动回滚 → 卸载”，全程核心不停机、无关插件纪元不变。

---

### E3：原版 JS `cordis` 兼容宿主（`cordis-compat-node`，落地 ADR-0050）

**目标：** 让基于原版 TypeScript/JavaScript `cordis` API 编写的存量插件能在 `cordis.toml` 中声明加载，并与 Rust/Python 插件共用生命周期和跨语言服务互调。

按三个递进子阶段推进，避免一次背负上游全部私有扩展包：

| 子阶段 | 范围 | 验收标准 |
|---|---|---|
| **C1：最小原版内核兼容** | 独立 Node 进程宿主 `cordis-compat-node` 经 UP/1 接核心；在 Node 内提供原版 `Context`、`Service`、`ctx.plugin`、`ctx.inject`、`ctx.provide`、`ctx.effect`、`ctx.on`/`ctx.emit`、`ctx.isolate`/`ctx.intercept`，把组件 Active / Pending / Disposed 生命周期同步映射到 Rust 核心 | 编写 3 个原版 `import { Context, Service } from 'cordis'` 风格插件，在 `cordis.toml` 声明加载；核心 `cordis status` 正确显示各实例状态，依赖撤回时逆序回收 JS 效应 |
| **C2：跨语言双向服务互调** | 在兼容宿主中将 Rust / Python 插件提供的服务自动投影为 `ctx.<service>` 异步代理；将兼容宿主中 JS 插件 `provide` 的服务经 UP/1 暴露给 Rust / Python 插件调用 | 同一份 `cordis.toml` 同时加载 Rust `kv-mem` + Python 插件 + 原版 JS 插件，完成三向互调与 Rust 提供方热替换后 JS 侧自动重绑 |
| **C3：上游实跑与边界矩阵** | 选取原版 `cordis` 核心扩展与 `deepseek-harness` 中解耦的独立模块进行实跑测试；发布明确的支持边界清单 | 输出公开兼容矩阵文档：明确同 Node 宿主内支持的同步 JS 语义（闭包、Proxy、同步 `waterfall next()`）与跨宿主异步契约边界 |

**E3 明确不做的事（架构护栏）：**
- 不在 Rust 核心里嵌入 V8 / QuickJS / N-API 同步回调；
- 不承诺零改动直接原地替换 `deepseek-harness` 的全部 316 个内部私有包；兼容宿主以“把可用原版 JS 插件接入多语言 `cordis.toml` 生态”为清晰定位。

---

### E4：公共标准 WIT 接口套件与标杆 Demo

**目标：** 沉淀一套跨语言通用的高质量接口契约与一眼看懂的开源示例，形成“换实现不改业务”的生态示范。

| 工作项 | 具体交付 | 所属位置 |
|---|---|---|
| `mcp@1` 桥接契约与插件 | 把任意 `Rust-cordis` 实例中注册的工具插件自动暴露为标准 MCP Server，可零侵入接入 Claude Code、Codex、Antigravity 与 DeepSeek Harness | `plugins/mcp-api/`、`plugins/mcp/` |
| 通用生态 WIT 接口套件 | 发布并稳定 `llm@1`（模型调用与流式输出）、`jobs@1`（长任务队列，消除 30s 超时痛点）、`storage@1`（按 `caller(metadata)` 强隔离的命名空间存储）及各自参考插件 | `interfaces/`、`plugins/` |
| 一分钟跨语言标杆 Demo | 一份 `cordis.toml` 同时装配 Rust 高性能组件 + Python AI/数据处理插件 + 原版 JS 兼容插件 + Web/桌面窗口，演示热替换不丢状态与进程崩溃自愈 | `examples/ecosystem-showcase/` |
| 面向外部贡献者的发布文档 | 插件编写快速上手、WIT 接口设计规范、发布到公共索引流程与三端排障手册 | `docs/`、`README.md` |

**E4 验收标准：**
1. `mcp@1` 插件经真实 MCP 客户端调用 `Rust-cordis` 内的 Rust 与 Python 插件工具，工具插件热替换后无需重启 MCP 客户端即可生效。
2. 标杆 Demo 在 macOS 与 Windows 真机完整跑通，按公开文档 5 分钟可复现。

## 跨阶段工程门禁与红线

每个阶段（E1–E4）严格执行“先基线验证、后动工、收尾复验”闭环：

1. **开工前先过 Lean 4 形式化验证（建议必跑）：** 新对话进入任意阶段写代码之前，先执行 `conda run -n base python tools/verify_semantics.py --evidence target/formal-semantics.json`，确认当前基线全部定理、声明、源码观测点与负对照全绿后再动工；若某阶段新增/演进核心或存储状态机，同步规划对应的形式化约束。
2. **三端验证不降级：** macOS + Windows + Linux 均保持 `cargo clippy --workspace --all-targets -- -D warnings` 零警告、全量 Rust 测试与 Python/TS SDK 测试通过。
3. **收尾复验不倒退：** 合并到 `main` 前再次运行 `tools/verify_semantics.py`（Lean 4 全部定理与负对照）和 `tools/conformance_run.py`（174 条上游行为核对），确认零回归。
4. **无冗余防御代码：** 不引入隐式文本脱敏（redact）、无依据的 ETag/哈希包装或冗余业务守卫层；安全边界仅按唯一事实所有者落在文件权限/ACL、`caller(metadata)` 与协议预算上。
5. **索引与技能同步：** 每阶段收尾同步更新 [cordis-first-principles](../skills/cordis-first-principles/SKILL.md)（若引入新开发者用法）并完成 AOCI 认知索引对齐。

## 新对话接续入口

开启新对话继续推进本计划时，建议直接带上前置验证指令并指定目标阶段，例如：

- `按 docs/18-public-ecosystem-roadmap.md 先跑一遍 Lean 4 形式化验证确认基线，通过后执行 E1（三端自动发版 CI 与一键安装脚本）`
- `按 docs/18-public-ecosystem-roadmap.md 先跑一遍 Lean 4 形式化验证确认基线，通过后执行 E2（cordis-registry/v1 与 installer 插件）`
- `按 docs/18-public-ecosystem-roadmap.md 先跑一遍 Lean 4 形式化验证确认基线，通过后执行 E3 的 C1+C2（cordis-compat-node 最小兼容闭环）`
- `按 docs/18-public-ecosystem-roadmap.md 先跑一遍 Lean 4 形式化验证确认基线，通过后执行 E4 的 mcp@1 插件与标杆 Demo`
