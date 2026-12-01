# Lean 设计模型

`formal/` 里的 Lean 4.19.0 模块是运行时的设计模型：它们把生命周期、效应、依赖绑定、协议、路由、持久化和插件组合写成可检查的状态机与定理，用来推敲设计、记录不变量。Rust 源码**不与这些模型机械绑定**，模型与实现之间的对应靠代码审查和真实回归测试维护；改动实现时如果改变了模型描述的行为，应同步修改或删除对应模型。

## 与生产代码机械相连的部分

只有下面这些文件由 Lean 程序直接生成，必须与 Lean 输出逐字节一致：

| 生成文件 | 来源 |
|---|---|
| `crates/cordis/src/lifecycle_generated.rs` | `Generate.lean`（经 `DecisionProgram` 认证的生命周期决策树） |
| `hosts/cordis-compat-node/src/event-dispatch.mjs` | `GenerateHostContracts.lean events` |
| `crates/cordis-artifact/src/manifest_policy.rs` | `GenerateHostContracts.lean manifest` |
| `plugins/mcp/src/sum.rs`、`plugins/mcp/tests/sum-cases.json` | `GenerateHostContracts.lean sum` / `sum-cases` |

另外两个 Node 程序 `formal/compat_effect_probe.mjs`、`formal/compat_event_probe.mjs` 在真实 JS 兼容宿主上回放 `CompatEffectVectors.lean`、`CompatEventVectors.lean` 算出的轨迹。

```sh
python3 tools/verify_semantics.py                    # 构建模型、拒绝 sorry/axiom 等逃逸、核对生成文件与 JS 轨迹
python3 tools/verify_semantics.py --write-generated  # 修改模型后重新生成上述文件
```

生命周期参考分支的来源是提交 `7e4dd5e41445be82af10def53fae315b5b83f7ea` 的 `fiber.rs` 和 `effect.rs`；上游 TypeScript 固定为 `261c5fdae6edb54e7ed4f071024f530acd18903b`。行为条款见[组件组合的行为规格](01-semantics.md)，实际场景映射见[上游一致性矩阵](04-conformance.md)。`docs/measurements/formal-runtime-*.md` 等是旧修订上的历史归档，其中提到的源码探针已删除。

## 模块

| 模块 | 对象与主要结论 |
|---|---|
| `Lifecycle` | 六种状态、纪元、迁移标记与输出；参考决策和决策树在全部输入、任意有限迹及无限流的有限前缀上相等 |
| `DecisionProgram` | 参数读取的所有权；求值保留结果和读取次序，每条合法路径至多读取一次同一参数 |
| `KernelRefinement` | `UInt64`/`USize` 到数学值的投影、refresh/finish 字段更新、`FiberId` 守卫边界、同快照双表登记 |
| `Bindings` | 任意长度依赖向量、可选缺席、提交绑定、隔离访问、通知快照校验、消费者保留与释放 |
| `Effects` | 唯一清理申请者、取消后的在途步骤、最后交回的逆变换、清理栈顺序 |
| `Admission` | 存活性与全部捕获纪元守卫在一次登记中共同成立 |
| `Scopes` | 任意合法不可变派生链的缓存与完整遍历相等；追加守卫保留旧约束；子纤程建立自身范围 |
| `Execution` | 任意任务事件轨迹保持唯一 token；拒收、悬挂和恢复保持任务归属；异步清理保持 LIFO 与首次错误 |
| `NativeOwnership` | Future 存活和同步 poll 期间保留 permit；额度有界；动态库关闭条件与关闭至多一次 |
| `Routing` | 每个出口引用至多归还一次；非法 release 原子拒绝；批次提交/回退、退休清扫、索引一致性 |
| `Protocol` | 首次写入与取消的权利交接、单次终态记账、回复权、FIFO、字节预算和 live-lease 账本 |
| `SdkProtocol` | TypeScript 移除 pending 与 Python `future.done()` 两种终态机制的单次结算和载荷归属 |
| `Persistence` | 任意合法写入轨迹的旧/新版本崩溃原子性、确认后的持久性、可重放恢复及检查点缓存事实 |
| `Deployment` | 任意有限依赖图上的选择恰为可达闭包；最小性、无重复、终止与目录过滤 |
| `Upstream` | 共享生命周期输入域上的状态、迁移动作与过时错误归属；任意输入列表上的逐点观测相等 |
| `KernelSemantics` | 控制循环入口不变量、机器身份耗尽、通知快照永久失效、完整服务读取与动态类型结果 |
| `BindingGraph` | 当前与提交绑定、root 服务、隔离域、接口次版本、替换提供者及父子边构造，接入可达闭包 |
| `Concurrency` | clone 借用、过时读取、CAS、释放、退休观察和映像取出之间的任意交错 |
| `AsyncSemantics` | poll、wake、Pending、取消、析构、permit 归还的微步骤；公平调度下清理最终完成 |
| `WireSemantics` | UP/1 信封、长度前缀、分片、多帧、整数宽度、剩余截止时间和请求标识前沿 |
| `RequestSemantics` | 整段请求的响应结算、发送完成、恢复执行、交付和取消；嵌套截止时间 |
| `CborSemantics` | 任意递归数据的 CBOR 字节语法、浮点位模式、bignum 归一化、资源标签和节点/深度预算 |
| `StorageProgram` | 逐 I/O 程序位置、错误返回、实际日志构造与原字节重放；任意前缀的恢复原子性 |
| `StorageControlFlow` | 文件发布、日志确认、写入分组、提交屏障的有序程序，任意长度计划和删除项 |
| `UpstreamSimulation` | 目标、尝试纪元、失败、忙碌阶段、清理栈和绑定提供者的状态关系；停顿步模拟 |
| `Architecture` | 事实权威、修订快照、版本契约、资源守恒、单调转移标识和可信来源 |
| `Composition` | 首次写入权与延后 hook、非空路由批次、清理身份和实际日志恢复之间的组合不变量 |
| `RevertibleEffects` | track 同态、严格效应组合、单次恢复与全局双射的适用域、任意已完成前缀的 LIFO 恢复 |
| `ReactiveCoeffects` | 按键定型的有限服务表、依赖满足与通知、捕获 Realm 的回收、派生隔离和元数据代数 |
| `PluginPrinciple` | 任意实例迹的通用控制器投影、嵌套插件组合、相同边界下替换、统一上下文、效应生成及身份不复用 |

定理的量化范围由 Lean 声明确定。容量可以是任意自然数，依赖向量、清理栈和输入迹可以有任意有限长度；具体机器字的增减和投影带有相应界限条件。
