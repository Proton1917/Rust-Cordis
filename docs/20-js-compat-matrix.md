# 原版 JS `cordis` 兼容宿主支持矩阵（`cordis-compat-node`）

本文档承接 [DOC-17 原版 Cordis 参照范围](17-upstream-ecosystem-compat.md)、[ADR-0050 兼容宿主提案](adr/0050-upstream-compat-host.md) 与 [公共生态路线图 E3](18-public-ecosystem-roadmap.md)，明确 `hosts/cordis-compat-node` 对原版 JavaScript/TypeScript `cordis` 插件的支持范围、同步语言语义与跨宿主异步边界。

## 架构职责划分

- **Rust 核心（`cordis` / `cordis-supervisor` / `cordis-runtime`）：** 唯一掌握组件实例的 `Active` / `Pending` / `Disposed` 状态、依赖满足与撤回、热替换纪元切换及清理触发时机；绝不嵌入 V8 / QuickJS / N-API。
- **Node 兼容宿主（`hosts/cordis-compat-node`）：** 独立 UP/1 进程，经 ESM 模块钩子解析 `import { Context, Service } from 'cordis'`，承担 JS 对象语义、闭包、`Proxy`、同步中间件链与模块缓存，并将每个声明的 JS 插件映射为真实 UP/1 `Component`。

## 能力支持矩阵

| 能力类别 | API / 行为 | 同 Node 宿主内 | 跨语言 / 跨宿主（UP/1） | 说明 |
|---|---|---|---|---|
| 上下文与代理访问 | `Context`、`ctx.<service>` | 同步支持 | 异步 Proxy 投影 | Rust / Python 提供的服务自动投影为 `ctx.<service>` 异步方法代理 |
| 服务声明与继承 | `class Foo extends Service`、`start()`/`stop()`、`ctx.provide` | 同步支持 | 自动导出为 UP/1 服务 | 可调用原型方法自动暴露为 `compat.<name>@1.0` 或显式映射的带版本接口 |
| 反应式依赖 | `ctx.inject`、`static inject` | 同步调和 | 核心驱动纪元调和 | 依赖撤回或 Rust 提供方热替换时，核心撤销旧纪元并按 LIFO 清理 JS 效应，随后以新绑定重建 |
| 子插件组合 | `ctx.plugin(fn \| obj \| ServiceClass, config)` | 同步支持 | 绑定父组件效应作用域 | 随父组件停用或依赖撤回级联逆序清理 |
| 可撤销效应 | `ctx.effect(() => cleanup)` | 严格 LIFO 逆序 | 登记至核心 UP/1 `effect` + `defer` | 清理顺序由效应作用域与核心协同保证 |
| 事件与同步瀑布 | `ctx.on`/`ctx.once`/`ctx.emit`/`ctx.parallel`/`ctx.waterfall(next)` | 完整同步/异步支持（含同步 `next()`） | 跨进程仅异步通知/服务调用 | 同步 `waterfall next()` 限于同一 Node 宿主进程内 |
| 隔离与拦截 | `ctx.isolate(key, realm)`、`ctx.intercept(key, meta)` | 完整支持 | 映射至 UP/1 `context_derive` | 同名服务可在不同隔离域指向不同提供方 |
| JS 原生语义 | 闭包、`this` 绑定、`Proxy`、ESM 模块缓存 | 完整支持 | 不跨进程共享内存 | 跨进程参数与返回值遵循 UP/1 CBOR 值与资源引用契约 |

## 明确不做的事（护栏）

1. 不在 Rust 核心内嵌 JavaScript 引擎或提供跨进程同步阻塞回调。
2. 跨宿主调用始终返回 `Promise`，禁止假定 Rust/Python 服务可同步调用或直接传递不可序列化的 JS 函数闭包。
3. 不承诺零改动原地托管 `deepseek-harness` 全部 316 个紧耦合私有包；面向可解耦、遵守 `cordis` 插件契约的原版 JS 模块提供标准接入能力。

## 验证覆盖

- `tests/compat-node/compat-semantics.test.mjs`：验证 C1 核心语义、C3 同宿主同步闭包/`Proxy`/`waterfall next()`、隔离域、拦截器及解耦 harness 风格模块（策略管道 + 工具注册表）。
- `tests/compat-node/e2e-cross-language.mjs`：使用真实 `cordis` 核心 + `cordis-host` 验证 C1（3 个原版 JS 插件生命周期与依赖撤回 LIFO 清理）与 C2（同一 `cordis.toml` 装配 Rust `kv-mem` + Python 插件 + 原版 JS 插件三向互调，以及 Rust `kv-mem` 运行中热替换后 JS 侧自动重绑并读回继承状态）。
