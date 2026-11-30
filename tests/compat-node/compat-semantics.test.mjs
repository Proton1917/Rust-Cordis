/**
 * E3 C1 + C3 unit & upstream-behavior verification suite for `cordis-compat-node`.
 * Tests authentic upstream JS Cordis semantics:
 * - Context, Service inheritance, ctx.plugin, ctx.inject, ctx.provide, ctx.effect (strict LIFO)
 * - Closures, Proxy property lookup, `this` binding
 * - Synchronous `ctx.waterfall` with `next()` middleware chain
 * - `ctx.isolate` and `ctx.intercept`
 * - Upstream-style registry/timer extensions & decoupled harness-style module patterns
 */

import assert from "node:assert/strict";
import test from "node:test";
import { Context, Service } from "../../hosts/cordis-compat-node/src/cordis.mjs";

test("调用方共享计数服务，登记无关服务保留现有消费者", () => {
    class Counter extends Service {
        count = 0;
        next() { return ++this.count; }
        caller() { return this.ctx; }
    }
    const root = new Context();
    const provider = root.plugin(ctx => ctx.provide("counter", new Counter(ctx)));
    const transitions = [];
    root.inject(["counter"], ctx => {
        transitions.push("start");
        assert.equal(ctx.counter.caller(), ctx);
        assert.equal(ctx.counter.next(), 1);
        ctx.effect(() => () => transitions.push("stop"));
    });
    root.provide("unrelated", {});
    assert.equal(root.counter.next(), 2);
    assert.equal(root.counter.caller(), root);
    assert.deepEqual(transitions, ["start"]);
    provider.dispose();
    assert.deepEqual(transitions, ["start", "stop"]);
});

test("子作用域清理报错后继续撤回服务并报告原错误", async () => {
    for (const asynchronous of [false, true]) {
        const root = new Context();
        const error = new Error("plugin cleanup failed");
        const child = root.plugin(ctx => {
            ctx.provide("widget", 42);
            ctx.plugin(inner => inner.effect(() => asynchronous
                ? async () => { throw error; }
                : () => { throw error; }));
        });
        if (asynchronous) await assert.rejects(child.disposeAsync(), e => e === error);
        else assert.throws(() => child.dispose(), e => e === error);
        assert.equal(root.widget, undefined);
    }
});

test("异步初始化期间撤销效应，随后交付的资源只清理一次", async () => {
    const root = new Context();
    const { promise, resolve } = Promise.withResolvers();
    let released = 0;
    const cancel = root.effect(() => promise);
    cancel();
    resolve(() => { released++; });
    await promise;
    assert.equal(released, 1);
    await root.disposeAsync();
    assert.equal(released, 1);
});

test("提前取消订阅后卸载旧插件，保留另一作用域的新订阅", () => {
    const root = new Context();
    let calls = 0;
    const listen = () => { calls++; };
    const child = root.plugin(ctx => ctx.on("ping", listen)());
    root.on("ping", listen);
    child.dispose();
    root.emit("ping");
    assert.equal(calls, 1);
});

test("服务启动失败与延迟清理失败向各自的调用方报告", async () => {
    const root = new Context();
    const errors = [];
    root.on("internal/error", function (error) {
        errors.push([this, error]);
    });
    const startupError = new Error("service start failed");
    let serviceContext;
    class FailingService extends Service {
        async start() {
            serviceContext = this.ctx;
            throw startupError;
        }
    }
    root.plugin(FailingService);
    const cleanupError = new Error("late cleanup failed");
    const pending = Promise.withResolvers();
    const cancel = root.effect(() => pending.promise);
    cancel();
    pending.resolve(async () => { throw cleanupError; });
    await new Promise(resolve => setImmediate(resolve));
    assert.equal(errors.length, 2);
    assert.equal(errors.find(([, error]) => error === startupError)?.[0], serviceContext);
    assert.equal(errors.find(([, error]) => error === cleanupError)?.[0], root);
    await root.disposeAsync();
});

test("同步入口接收异步回调时隔离失败，卸载失败插件登记的服务", async () => {
    const root = new Context();
    const observed = [];
    root.on("internal/error", error => observed.push(error.message));
    const fail = name => Promise.reject(new Error(name));
    root.plugin(async ctx => {
        ctx.provide("partial", 1);
        await fail("plugin");
    });
    root.inject([], async ctx => {
        ctx.provide("temporary", 2);
        await fail("inject");
    });
    root.once("tick", () => fail("emit"));
    root.emit("tick");
    root.plugin(ctx => ctx.effect(() => () => fail("dispose"))).dispose();
    await new Promise(resolve => setImmediate(resolve));
    assert.deepEqual(observed.sort(), ["dispose", "emit", "inject", "plugin"]);
    assert.equal(root.partial, undefined);
    assert.equal(root.temporary, undefined);
    await root.disposeAsync();
});

test("并行监听同时发生同步和异步错误，所有监听均被调用", async () => {
    const root = new Context();
    root.on("tick", async () => { throw new Error("async"); });
    root.on("tick", () => { throw new Error("sync"); });
    let delivered = false;
    root.on("tick", () => { delivered = true; });
    await assert.rejects(root.parallel("tick"), error =>
        error instanceof AggregateError &&
        error.errors.map(reason => reason.message).join(",") === "async,sync");
    assert.ok(delivered);
    await root.disposeAsync();
});

test("一个消费者激活失败时其部分服务撤回，其他消费者仍收到依赖", () => {
    const root = new Context();
    const errors = [];
    root.on("internal/error", error => errors.push(error.message));
    root.inject(["dep"], ctx => {
        ctx.provide("partial", 1);
        throw new Error("activation");
    });
    let received;
    root.inject(["dep"], ctx => { received = ctx.dep; });
    root.plugin(ctx => ctx.provide("dep", 42));
    assert.equal(root.partial, undefined);
    assert.equal(root.dep, 42);
    assert.deepEqual(errors, ["activation"]);
    assert.equal(received, 42);
    root.dispose();
});

test("C1: Service class, ctx.plugin, ctx.inject, and strict LIFO ctx.effect cleanup", async () => {
    const events = [];

    class DatabaseService extends Service {
        static name = "database";
        constructor(ctx, config) {
            super(ctx, "database", true);
            this.prefix = config?.prefix ?? "db:";
            this.rows = new Map();
            ctx.effect(() => {
                events.push("db:effect-1-init");
                return () => events.push("db:effect-1-dispose");
            });
            ctx.effect(() => {
                events.push("db:effect-2-init");
                return () => events.push("db:effect-2-dispose");
            });
        }
        put(k, v) {
            this.rows.set(this.prefix + k, v);
        }
        get(k) {
            return this.rows.get(this.prefix + k);
        }
        stop() {
            events.push("db:stop");
        }
    }

    const consumerPlugin = {
        name: "consumer",
        inject: ["database"],
        apply(ctx) {
            ctx.database.put("hello", "world");
            ctx.effect(() => {
                events.push("consumer:effect-a-init");
                return () => events.push("consumer:effect-a-dispose");
            });
            ctx.effect(() => {
                events.push("consumer:effect-b-init");
                return () => events.push("consumer:effect-b-dispose");
            });
        },
    };

    const root = new Context();
    const consumerScope = root.plugin(consumerPlugin);
    // Consumer is pending before database arrives
    assert.deepEqual(events, []);

    const dbScope = root.plugin(DatabaseService, { prefix: "ns:" });
    assert.equal(root.database.get("hello"), "world");
    assert.deepEqual(events, [
        "db:effect-1-init",
        "db:effect-2-init",
        "consumer:effect-a-init",
        "consumer:effect-b-init",
    ]);

    // Withdraw database -> service withdrawal unwinds consumer effects in strict LIFO FIRST,
    // then database tears down its own resources in strict LIFO!
    events.length = 0;
    dbScope.dispose();
    assert.equal(root.database, undefined);
    assert.deepEqual(events, [
        "consumer:effect-b-dispose",
        "consumer:effect-a-dispose",
        "db:effect-2-dispose",
        "db:effect-1-dispose",
        "db:stop",
    ]);

    consumerScope.dispose();
});

test("C3: Synchronous waterfall next() chain, closures, Proxy, and isolate/intercept", () => {
    const root = new Context();
    const trace = [];

    // Closure-capturing synchronous waterfall middleware (authentic upstream JS Cordis behavior)
    const multiplier = 2;
    root.on("compute", (val, next) => {
        trace.push("mw1:before");
        const out = next(val + 1);
        trace.push("mw1:after");
        return out * multiplier;
    });
    root.on("compute", (val, next) => {
        trace.push("mw2:before");
        const out = next(val + 10);
        trace.push("mw2:after");
        return out;
    });

    const result = root.waterfall("compute", 5);
    // ((5 + 1) + 10) * 2 = 32
    assert.equal(result, 32);
    assert.deepEqual(trace, ["mw1:before", "mw2:before", "mw2:after", "mw1:after"]);

    // Isolation: same service name resolves to distinct providers in separate realms
    root.provide("store", { label: "root-store" });
    const isolated = root.isolate("store", "sandbox");
    assert.equal(isolated.store, undefined);
    isolated.provide("store", { label: "sandbox-store" });
    assert.equal(root.store.label, "root-store");
    assert.equal(isolated.store.label, "sandbox-store");

    // Interception metadata merges from outer to inner and attaches to caller-aware services
    const metaService = {
        [Symbol.for("cordis.caller")](_ctx, meta) {
            return { meta };
        },
    };
    root.provide("tagged", metaService);
    const derived = root.intercept("tagged", { tenant: "alpha", level: 1 }).intercept("tagged", { level: 2 });
    assert.deepEqual(derived.tagged.meta, { tenant: "alpha", level: 2 });

    root.dispose();
});

test("C3: Decoupled harness-style tool-registry + middleware module runs unmodified", () => {
    // Representative decoupled module pattern from upstream Cordis / deepseek-harness:
    // ToolRegistry Service + Policy Middleware Plugin + Consumer Tool Plugin.
    class ToolRegistry extends Service {
        static name = "tools";
        constructor(ctx) {
            super(ctx, "tools", true);
            this._tools = new Map();
        }
        register(name, handler) {
            this._tools.set(name, handler);
            return this.ctx.effect(() => () => this._tools.delete(name));
        }
        invoke(name, input) {
            const handler = this._tools.get(name);
            if (!handler) throw new Error(`Tool not found: ${name}`);
            return this.ctx.waterfall("tool/before-invoke", { name, input }, (req) => handler(req.input));
        }
        list() {
            return [...this._tools.keys()];
        }
    }

    function auditMiddleware(ctx) {
        ctx.on("tool/before-invoke", (req, next) => {
            const out = next({ ...req, input: req.input.trim() });
            return `[audited:${req.name}] ${out}`;
        });
    }

    const echoToolPlugin = {
        name: "echo-tool",
        inject: ["tools"],
        apply(ctx) {
            ctx.tools.register("echo", (text) => text.toUpperCase());
        },
    };

    const root = new Context();
    root.plugin(ToolRegistry);
    root.plugin(auditMiddleware);
    const toolScope = root.plugin(echoToolPlugin);

    assert.deepEqual(root.tools.list(), ["echo"]);
    assert.equal(root.tools.invoke("echo", "  hello cordis  "), "[audited:echo] HELLO CORDIS");

    // Disposing the tool plugin automatically unregisters its tool via ctx.effect
    toolScope.dispose();
    assert.deepEqual(root.tools.list(), []);
    assert.throws(() => root.tools.invoke("echo", "x"), /Tool not found/);

    root.dispose();
});

test("C1 regression: unloading same-name providers in registration order (A then B) never resurrects disposed A", () => {
    const root = new Context();
    const observed = [];

    root.inject(["svc"], (ctx) => {
        const label = ctx.svc.label;
        observed.push(`bind:${label}`);
        ctx.effect(() => () => observed.push(`unbind:${label}`));
    });

    const scopeA = root.plugin((ctx) => {
        ctx.provide("svc", { label: "A" });
    });
    assert.equal(root.svc?.label, "A");

    const scopeB = root.plugin((ctx) => {
        ctx.provide("svc", { label: "B" });
    });
    assert.equal(root.svc?.label, "B");

    // Unload A first (while B is active) -> B must remain active
    scopeA.dispose();
    assert.equal(root.svc?.label, "B");

    // Unload B next -> both A and B are disposed, so svc MUST be undefined and NOT resurrect A
    scopeB.dispose();
    assert.equal(root.svc, undefined);
    assert.deepEqual(observed, ["bind:A", "unbind:A", "bind:B", "unbind:B"]);

    root.dispose();
});

test("C1 regression: unloading same-name providers in reverse order (B then A) falls back to live A", () => {
    const root = new Context();
    const observed = [];

    root.inject(["svc"], (ctx) => {
        const label = ctx.svc.label;
        observed.push(`bind:${label}`);
        ctx.effect(() => () => observed.push(`unbind:${label}`));
    });

    const scopeA = root.plugin((ctx) => {
        ctx.provide("svc", { label: "A" });
    });
    const scopeB = root.plugin((ctx) => {
        ctx.provide("svc", { label: "B" });
    });
    assert.equal(root.svc?.label, "B");

    // Unload B first -> A is still alive, so consumer rebinds to A
    scopeB.dispose();
    assert.equal(root.svc?.label, "A");

    // Unload A -> svc becomes undefined
    scopeA.dispose();
    assert.equal(root.svc, undefined);
    assert.deepEqual(observed, ["bind:A", "unbind:A", "bind:B", "unbind:B", "bind:A", "unbind:A"]);

    root.dispose();
});

test("C1: 同步 watcher 重入时消费者使用当前存活的服务", () => {
    const localConsumer = [];
    const root = new Context();

    const svcA = { label: "A", id: () => "A" };
    const svcB = { label: "B", id: () => "B" };
    let scopeB = null;

    // Sync watcher observes A and immediately registers same-name B on root
    root.inject(["svc"], (ctx) => {
        if (ctx.svc === svcA && !scopeB) {
            scopeB = root.plugin((bCtx) => {
                bCtx.provide("svc", svcB);
            });
        }
    });

    // Independent local consumer must finish bound to B
    root.inject(["svc"], (ctx) => {
        const label = ctx.svc.label;
        localConsumer.push(`bind:${label}`);
        ctx.effect(() => () => localConsumer.push(`unbind:${label}`));
    });

    const scopeA = root.plugin((aCtx) => {
        aCtx.provide("svc", svcA);
    });

    assert.equal(root.svc, svcB);
    assert.equal(localConsumer[localConsumer.length - 1], "bind:B");

    // Now test re-entrant withdraw: watcher observes fallback to A and immediately registers C
    const svcC = { label: "C", id: () => "C" };
    let scopeC = null;
    root.inject(["svc"], (ctx) => {
        if (ctx.svc === svcA && !scopeC) {
            scopeC = root.plugin((cCtx) => {
                cCtx.provide("svc", svcC);
            });
        }
    });

    scopeB.dispose();
    assert.equal(root.svc, svcC);
    assert.equal(localConsumer[localConsumer.length - 1], "bind:C");

    // Re-entrant cascading withdraw: withdrawing C triggers watcher to also dispose A -> final none
    let cascadeTriggered = false;
    root.inject(["svc"], (ctx) => {
        if (ctx.svc === svcA && !cascadeTriggered) {
            cascadeTriggered = true;
            scopeA.dispose();
        }
    });

    scopeC.dispose();
    assert.equal(root.svc, undefined);

    root.dispose();
});
