# 原版 JS `cordis` 兼容宿主支持范围（`cordis-compat-node`）

这份文档说明 `hosts/cordis-compat-node` 对原版 JavaScript/TypeScript `cordis` 插件的支持范围，以及同进程同步写法和跨进程异步调用之间的界线。相关背景见 [DOC-17 原版 Cordis 参照范围](17-upstream-ecosystem-compat.md) 与 [ADR-0050](adr/0050-upstream-compat-host.md)。

## 两边各管什么

- **Rust 核心（`cordis` / `cordis-supervisor` / `cordis-runtime`）：** 管实例的 `Active` / `Pending` / `Disposed` 状态、依赖满足与撤回、热替换切换和清理时机。核心里不嵌 V8、QuickJS 或 N-API。
- **Node 兼容宿主（`hosts/cordis-compat-node`）：** 作为独立的 UP/1 进程运行。通过 Node 的 ESM 模块钩子把 `import { Context, Service } from 'cordis'` 指到兼容层，在 Node 里保留闭包、`Proxy`、`this` 绑定和同步中间件链，同时把声明的每个 JS 插件注册成真正的 UP/1 组件交给核心管理。

## 支持情况一览

| 类别 | API / 行为 | 同一个 Node 宿主内 | 跨语言 / 跨进程（UP/1） | 说明 |
|---|---|---|---|---|
| 上下文与属性代理 | `Context`、`ctx.<service>` | 同步可用 | 异步 Proxy 代理 | Rust / Python 提供的服务会自动挂成 `ctx.<service>`，方法调用返回 `Promise` |
| 服务类与提供 | `class Foo extends Service`、`start()`/`stop()`、`ctx.provide` | 同步可用（存活提供方栈，不复活已卸载服务） | 自动导出与按子作用域撤回 | 对象和原型上的方法会自动导出，支持 `camelCase` 和 `snake_case` 调用；父插件继续运行、子作用域撤回服务时经 UP/1 实时下线，跨语言消费者会立即观察到撤回 |
| 依赖注入 | `ctx.inject`、`static inject` | 同步反应 | 由核心驱动重绑 | 上游依赖被撤回或热替换时，核心先停用旧实例并按逆序清理 JS 效应，再用新绑定重建 |
| 子插件组合 | `ctx.plugin(fn \| obj \| ServiceClass, config)` | 同步可用 | 挂在父组件作用域下 | 子作用域可独立卸载并撤回其提供的跨语言服务；父组件停用时一起按逆序清理 |
| 效应清理 | `ctx.effect(() => cleanup)` | 子作用域先释放，同一作用域内按登记逆序清理 | 核心通过 UP/1 驱动 JS 根作用域退出 | 提前撤销后，异步初始化稍后交回的清理函数仍执行一次 |
| 事件与瀑布链 | `ctx.on`/`ctx.once`/`ctx.emit`/`ctx.parallel`/`ctx.waterfall(next)` | 完整支持（含同步 `next()`） | 仅同 Node 进程内生效 | 跨进程通知与调用请使用显式服务契约；同步 `waterfall next()` 只在同一个 Node 进程内生效 |
| 隔离与拦截 | `ctx.isolate(key, realm)`、`ctx.intercept(key, meta)` | 完整支持 | 仅同 Node 进程内生效 | 同名服务在 Node 宿主内可按隔离域区分，非默认域服务不自动导出到 UP/1；暂不自动透传为跨进程 UP/1 `context_derive` |
| JS 语言特性 | 闭包、`this` 绑定、`Proxy`、模块缓存 | 完整支持 | 不跨进程共享内存 | 跨进程传参和返回值走 UP/1 CBOR 编解码 |

## 不支持什么

1. Rust 核心里不内嵌 JS 引擎，也不提供跨进程的同步阻塞回调。
2. 跨进程调 Rust/Python 服务一律是异步的（返回 `Promise`），不能直接传不可序列化的 JS 闭包。
3. 不保证零改动直接托管紧耦合的大型私有包集合；适合按标准 `cordis` 插件方式写的独立 JS 模块。

## 测试文件

兼容宿主接受带或不带 UTF-8 BOM 的 JSON 清单。一个具名入口导入失败时，该组件激活会报告入口文件和原始错误，其他组件继续握手和提供服务。整份清单必须能解析，组件名称在组内保持唯一。

异步效应初始化失败时，宿主记录原错误，并通过创建效应的上下文派发 `internal/error`。错误监听器自身的异常写入标准错误。初次挂载期间的插件激活和服务导出由核心等待，失败会结束本次挂载。运行中的异步子插件激活失败时，宿主清理该次激活已经登记的资源。

Lean 模型给出正常结算与拒绝在提前撤销前后的四组动作。验证器用 Node 的严格拒绝模式运行同样的输入，比较通知、清理时机，并检查另一个插件仍能响应服务调用。[Lean 模型](../formal/Effects.lean) · [Node 对照程序](../formal/compat_effect_probe.mjs)

宿主从生成模块取得事件派发方法。任意有限登记序列的顺序和撤销规则、单次延续、并行结算顺序由 Lean 定理给出。验证器比较生成源码，并用四组实际调用核对这些方法在公开上下文中的行为。带末端函数的 `waterfall` 由每层调用 `next()` 进入下一层，`next(...values)` 可以显式更新后续参数。[定理与实现前提](../formal/bridges/host-contracts.json) · [宿主观测程序](../formal/compat_event_probe.mjs)

- [tests/compat-node/compat-semantics.test.mjs](../tests/compat-node/compat-semantics.test.mjs)：测 `Context`、`Service`、逆序清理、同步 `waterfall next()`、隔离/拦截和解耦工具注册表模块。
- [tests/compat-node/e2e-cross-language.mjs](../tests/compat-node/e2e-cross-language.mjs)：拉起真实 `cordis` 核心，实测 3 个原版 JS 插件的生命周期与撤回清理，以及 Rust `kv-mem` + Python + 原版 JS 三向互调和热替换后 JS 自动重连。
