# 系统验证义务与完成条件

对一次 Git 修订，系统验证回答三个问题：规约中的命题是否成立，用户依赖的行为是否进入规约，实际交付的代码是否实现这些行为。报告中三者各有证据。一个典型例子是计词作业：WIT 与 Rust 同时声明 `status(id)`，说明两端都提供这个调用。用户需要的性质是，按该编号读到的是执行者发布的结果。验证后者要从调用方经过队列读回结果，并检验失败与取消如何反映在同一编号上。[义务定义](../formal/system-obligations.toml)

## 义务集合的来源

固定修订后，验证器从下列来源构造有限集合。报告中的每个标识都保留来源或对应的权威记录。

| 义务 | 独立枚举来源 | 满足条件 |
|---|---|---|
| 系统性质 `system:` | 部署、执行、跨语言、业务及交付契约（22 项） | 满足该项的 `condition`，在其 `paths` 与具名子包 `scopes` 范围内由 Lean 审计与 `system_witnesses.py` 真实端到端测试共同核验 |
| 规范与协议清单（双向防漂移） | 组件语义 117 条编号条款与 UP/1 35 项方法表与登记集合双向核对 | 新增或删改文档条款/协议方法必须同步登记，具体行为由对应 Lean 模型、174 项上游场景及 `system:context`/`system:transport` 统一消解，避免重复计账 |
| 公开服务与事件 `shape:`、`service:`、`event:` | WIT 解析器读取公开包与事件元数据，Rust 语法树读取生产源码中的接口 trait、`#[event]` 声明及 `provide_builtin` / `provide_builtin_in` 注册，与登记表双向核对 | `shape:` 核对 WIT 与 Rust 的异步标记、参数个数、参数名、归一化参数与返回类型骨架，核对 WIT 与 Rust 事件种类及载荷类型，并核对运行时内置服务与 SDK trait 的版本及方法集合；`service:` 与 `event:` 依照逐方法与逐事件业务承诺核对具体提供方（含旧版兼容内置接口） |
| 模型与上游场景 `model:`、`scenario:` | 既有源码桥接契约、固定上游修订的测试及 Rust 一致性矩阵 | 前者依据当前修订的 Lean 内核审计核对每个命题的归属；后者要求同一修订的实际测试记录匹配，且重新校验收据中每一项 `source_sha256` 与磁盘文件字节一致。语言特有条目保留理由 |
| 实现归属与生成模块 `generated:` | Git 跟踪及工作区新增的非忽略生产文件均在 `implementation` 登记归属并强制零未归属（`--require-assigned`），未知顶层目录直接报错；仅对全部函数由 Lean 生成的模块（`lifecycle_generated.rs`、`event-dispatch.mjs`、`sum.rs`、`manifest_policy.rs`）建立逐文件生成等价义务 | 避免为静态资产、许可证、样式表与包清单制造无法收敛的逐文件形式化待办；常规手写模块通过其归属的 `system:`、`service:`、`event:`、`protocol:`、`model:` 与 `scenario:` 真实端到端及容错恢复见证消解 |

扫描以本仓库的交付目录为依据。测试、基准、文档、证明和 CI 本身在 `outside_implementation` 中逐路径列出，供复核分类。第三方编译器和依赖、操作系统、外部插件回调与调度进展属于各项证明的环境条件。Rust 宏展开产生的隐式入口、动态加载、特性组合、CLI 选项和 SDK 导出还需要分别从交付物反查；`system:public_surfaces` 记录这项工作。两个相邻模块各有证明时，跨模块提交、撤销或资源交接仍有自己的义务。[架构职责](component-ownership.md) · [已有证明及其前提](formal-semantics.md)

## 证据与收敛

令第一个集合 \(V_r\) 为修订 \(r\) 的义务，第二个集合 \(D_r\) 为证据种类和标识均匹配的已满足义务。待处理集合为 \(U_r=V_r\setminus D_r\)。只有同一干净修订的完整成功报告可用于复用 Lean 或执行证据。声明本身的一致性由本次直接运行的工具判定。报告缺失时列出待取证项，错误修订、清单漂移、失败证据和结构不一致会产生失败报告。

每次处理一个具体标识，先读其行为、实现范围与接受条件，再从现有证据中找对应的命题、执行入口和实际观察者。若现有证据只涉及模型、有限输入或单一组件，保留其实际意义，并将剩余条件留在该标识下。新的消解规则在验证器中提交，使用针对该标识的实际证明或执行结果。修改 TOML 中的文字本身无法签发通过结果。外部公理、可信翻译、有限观测和手工对应均须写明。

例如，`system:inflight_tool_replacement` 核对同一 MCP 端点上旧请求的退役错误、新请求取得的 Python 版本，以及显式重提前后由提供方写出的业务记录。证据来自已经执行的公开接口场景。这一项关闭后，`system:transport` 仍要求对任意允许交错说明资源归属。证据生产器、测试断言和 CI 的来源可信属于接受报告的前提；归档文件应从对应 CI 运行或自己执行的验证器取得。

同一范围内，新增有效证据可使 \(U_r\) 缩小。改变规范、证据要求、生产入口或范围时建立新基线；`--compare` 分别列出新增、撤销、改写、重新打开和实际消解的义务。减少检查范围和增强证据在报告中有各自的数字。

**完成判据**是枚举核对一致、全部适用义务具备要求的证据、实现责任均有归属，以及公开边界和跨组件组合的充分性义务已经消解。该结论相对于列出的系统边界、环境假设与该修订成立。规范完备性的进一步论证需要从用户目标、可达入口和可观察的成功、失败、撤销及恢复结果反推规范，并核对其组合。当前编码的来源足以发现这些集合的差异，开放边界继续出现在剩余集合中。数值衡量待满足的证据条件；缺陷数量属于另一个问题。

## 使用

在仓库根目录运行下列命令。仅盘点时使用仓库固定的只读上游检出。完整 CI 在同一次工作流内先产生两个证据文件，再生成和上传 `system-obligations.json`。

```sh
python3 tools/system_obligations.py --require-assigned --output target/inventory.json
python3 tools/system_witnesses.py --output target/system-witnesses.json
python3 tools/system_obligations.py \
  --formal target/formal-semantics.json --upstream-report target/conformance-report.json \
  --witnesses target/system-witnesses.json --require-closed --output target/system-obligations.json
jq '.by_kind, .open_by_kind, .unassigned_paths' target/system-obligations.json
```

默认命令退出 0 表示清单核对成功，系统结论读取 `system_status`。`--require-assigned` 在清单一致但存在未归属生产实现文件时退出 2（CI 默认启用以阻断任务空间外溢）。`--require-closed` 退出 0 表示系统已关闭，退出 2 表示范围已对账且仍有开放义务。退出 1 表示清单或证据检查失败。两个版本均有报告时，可在生成下一份报告的命令中加入 `--compare 先前的报告路径`。[验证入口](../tools/system_obligations.py)
