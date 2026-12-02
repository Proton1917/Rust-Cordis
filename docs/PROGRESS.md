# 运行时版本与设计状态

| 对象 | 状态 |
|---|---|
| 开发中，核心 0.1.12 | 新工程和发行包模板启用内嵌原生宿主。原生库的发现、服务调用、换代和状态迁移可在应用进程内执行，现有进程部署继续按配置运行。[部署指南](guide.md) |
| v0.2.5 发行版 | macOS arm64，宿主 ABI 1.1，Rust SDK 0.2.1。核心 0.1.4 可在停机后查询最后确认的程序绑定。[发布数据](measurements/release-v0.2.5.json) |
| 源码基线 | `85860d8` 将单项替换与回滚接入批次流程，按调用方在内存保存最近批次结果。该提交还包含 SDK 0.2.2、ABI 1.2 布局识别和插件库级 Tokio 上下文。 |
| v0.2.6 发行版 | macOS arm64，宿主 ABI 1.2，Rust SDK 0.2.2。 核心 0.1.5 让一个状态目录由一个核心写入，在线查询核对快照所属进程。开发工具 0.2.5 生成的工程分别从源码目录与 Cargo 构建目录发现插件，把已确认的插件副本保存在 `.cordis/plugins`。 |
| v0.2.7 发行版 | macOS arm64，宿主 ABI 1.2。Rust SDK 0.2.3 将异步结果布局纳入类型化调用判断。核心 0.1.6 分开管理检查点和状态快照的暂存文件，按插件目录协调并发安装，在管理队列外等待宿主重启。开发工具 0.2.6 按平台文件名寻找预编译库，Python SDK 0.1.1 在提前取消时归还请求名额和资源引用。 |
| v0.2.8 发行版 | macOS arm64，核心 0.1.7、宿主 0.1.3、Rust SDK 0.2.4。内核修正实例清理和并发依赖通知；宿主处理卸载结果、候选拒绝和库记录回收。Python SDK 0.1.2 按期返回超时，TypeScript SDK 0.2.1 和网页 SDK 0.1.1 改进分片接收。[审查结果与测量](measurements/v0.2.8-review.md) |
| v0.2.9 发行版 | 核心 0.1.8 同步提交程序来源、部署配置与检查点，并撤回挂载失败的后端。监管器 0.1.5 在配置恢复后解冻原实例，在库释放出错后查询回收阈值。TypeScript SDK 0.2.2 修复排队超时和后台任务报错，HTTP 0.1.3 内置网页 SDK 0.1.2。 |
| v0.2.10 发行版 | 核心 0.1.9 协调离线读取与部署恢复，在停机撤回实例前保存已激活的来源。 |
| v0.3.0 发行版 | macOS arm64，核心 0.1.10、宿主 0.1.4、开发工具 0.3.0、Rust SDK 0.3.0。格式 2 默认共用原生宿主，`cordis.manage@2.0` 返回可查询票据。部署决定统一处理配置、程序来源和检查点，开发工具支持跨目录应用打包。原生 ABI 沿用 1.2。[发布页](https://github.com/Proton1917/Rust-Cordis/releases/tag/v0.3.0) · [部署修订与实测](measurements/deployment-revision.md) |
| v0.3.1 发行版 | 核心 0.1.11 恢复部署后应用当前 TOML，自动票据使用 UUID。监管器 0.1.8 按影响范围捕获检查点，宿主 0.1.5 按接收顺序处理回调登记和释放。Python SDK 0.1.4 将写入等待计入调用预算。[发布页](https://github.com/Proton1917/Rust-Cordis/releases/tag/v0.3.1) |
| v0.4.0 发行版 | macOS arm64、Linux x86_64 与 Windows x86_64 MSVC 三端正式发行包。新增完整 Windows MSVC 支持与 8 MiB 运行时栈配置，以及 E1–E4 扩展：三端 CI/发版与一键安装脚本、`cordis-registry/v1` 与 `cordis-installer` 热插拔插件、原版 JS `cordis` 兼容宿主 `hosts/cordis-compat-node`、`mcp@1`/`llm@1`/`jobs@1`/`storage@1` 公共接口与跨语言综合示例。[发布页](https://github.com/Proton1917/Rust-Cordis/releases/tag/v0.4.0) |
| v0.4.1 发行版 | 修复跨隔离域命名事件广播泄漏（`emit_named_filtered` / `parallel_named_filtered`）；移除 25 个脆弱正则源码探针并精简 `storage.rs` 与 `rpc.rs`；补齐 14 套端到端与协议测试及 `system_witnesses.py` 见证体系，341 项系统验证义务（含 22 项系统性质、62 项服务、3 项公开事件、806 条 Lean 定理与 174 条上游场景）全量闭环。[发布页](https://github.com/Proton1917/Rust-Cordis/releases/tag/v0.4.1) |
| v0.4.2 发行版 | 运行时、插件与 SDK 行为同 v0.4.1。撤下系统义务对账与见证收据（`system_obligations.py`、`system_witnesses.py`、`formal/bridges`、`formal/notes`），Lean 改作设计模型，只有生成文件与之逐字节核对，UP/1 与存储模型按当前实现修订；CI 直接运行端到端测试并缓存 Rust 依赖编译，端到端测试的进程与构建脚手架合并到 `cordis-testkit::e2e`；发行包打包、隐私扫描与安装冒烟测试改在发版工作流执行，手动触发可作发版前演练。[发布页](https://github.com/Proton1917/Rust-Cordis/releases/tag/v0.4.2) |
| v0.4.3 发行版 | 核心按库文件与宿主程序的身份缓存原生描述符，重启时跳过探测子进程；发行包配置把安装副本放到 `.cordis/plugins`，来源目录保持 `plugins`。macOS 上 HTTP 加日志的最小部署，重启到 HTTP 可响应由约 1.9 s 降到约 0.46 s，常驻内存约 28 MB 不变。[发布页](https://github.com/Proton1917/Rust-Cordis/releases/tag/v0.4.3) |

支撑 v0.3.0 发行的运行验证与对照测量来自 macOS arm64。Linux x86_64 的 PSS 和时延留待该平台测量。实现量报告分别统计手写生产代码、构建工具、交付模板和生成源码。固定入口实验止于标量门槛。[测量范围与统计明细](measurements/deployment-revision.md)

既有验收场景见[运行时验收范围](14-roadmap-phase2.md)，原版 JS 包源码兼容见[兼容专项](17-upstream-ecosystem-compat.md)，公共生态四阶段计划图见[公共生态架构与实施计划图](18-public-ecosystem-roadmap.md)，旧版本的开发与测量见[历史记录](history/progress-2026-11-16.md)。

核心 0.1.5 先在 `runtime.plugin_dir` 发现插件，随后按 `runtime.source_dirs` 的声明顺序查找其他来源。旧脚手架工程升级核心后，在现有 `[runtime]` 下添加 `source_dirs = ["plugins"]` 即可直接发现源码目录里的清单。保留原来的 `plugin_dir` 能继续找到先前已确认的副本；有运行历史的工程清理 Cargo 目录前，应按 `cordis status --offline` 给出的目录保留这些副本。新建工程的安装目录独立于 Cargo 目录。
