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
import { mountCompatPlugin } from "../../hosts/cordis-compat-node/src/bridge.mjs";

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

test("C1/C2 regression: re-entrant provide in sync watcher keeps causal order for local and bridge", () => {
    const bridgeEvents = [];
    const localConsumer = [];
    const root = new Context({}, {
        bridge: {
            onProvide(name, value) {
                bridgeEvents.push(`provide:${name}:${value.label}`);
            },
            onWithdraw(name, _value, _realm, nextActive) {
                bridgeEvents.push(`withdraw:${name}->${nextActive ? nextActive.label : "none"}`);
            },
        },
    });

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
    assert.deepEqual(bridgeEvents, ["provide:svc:A", "provide:svc:B"]);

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

    bridgeEvents.length = 0;
    scopeB.dispose();
    assert.equal(root.svc, svcC);
    assert.equal(localConsumer[localConsumer.length - 1], "bind:C");
    assert.deepEqual(bridgeEvents, ["withdraw:svc->A", "provide:svc:C"]);

    // Re-entrant cascading withdraw: withdrawing C triggers watcher to also dispose A -> final none
    let cascadeTriggered = false;
    root.inject(["svc"], (ctx) => {
        if (ctx.svc === svcA && !cascadeTriggered) {
            cascadeTriggered = true;
            scopeA.dispose();
        }
    });

    bridgeEvents.length = 0;
    scopeC.dispose();
    assert.equal(root.svc, undefined);
    assert.deepEqual(bridgeEvents, ["withdraw:svc->A", "withdraw:svc->none"]);

    root.dispose();
});

test("C2 regression: mountCompatPlugin re-entrant provide/withdraw finishes on latest provider and releases initial queue", async () => {
    const exportedLog = [];
    const activeCoreServices = new Map();
    const masterDefers = [];

    const mockUpContext = {
        async effect(body, label) {
            const defers = [];
            const providedHere = [];
            const scope = {
                async defer(fn) {
                    defers.push(fn);
                    if (label.startsWith("compat:")) masterDefers.push(fn);
                },
                async provide(iface, provider) {
                    activeCoreServices.set(iface, provider);
                    providedHere.push(iface);
                    exportedLog.push(`core-provide:${iface}:${provider.who()}`);
                },
            };
            await body(scope);
            return {
                async dispose() {
                    for (const iface of providedHere.splice(0).reverse()) {
                        activeCoreServices.delete(iface);
                        exportedLog.push(`core-dispose:${iface}`);
                    }
                    for (const fn of defers.splice(0).reverse()) {
                        await fn();
                    }
                },
                close() {},
            };
        },
    };

    let triggerDynamicCycle = null;
    let triggerReentryWithdraw = null;
    const pluginModule = {
        default(ctx) {
            const svcA = { who: () => "A" };
            const svcB = { who: () => "B" };
            const svcC = { who: () => "C" };
            let scopeB = null;
            let scopeC = null;

            ctx.inject(["svc"], (ready) => {
                if (ready.svc === svcA && !scopeB) {
                    scopeB = ctx.plugin((bCtx) => {
                        bCtx.provide("svc", svcB);
                    });
                }
            });

            const scopeA = ctx.plugin((aCtx) => {
                aCtx.provide("svc", svcA);
            });

            triggerReentryWithdraw = async () => {
                ctx.inject(["svc"], (ready) => {
                    if (ready.svc === svcA && !scopeC) {
                        scopeC = ctx.plugin((cCtx) => {
                            cCtx.provide("svc", svcC);
                        });
                    }
                });
                await scopeB.disposeAsync();
            };

            triggerDynamicCycle = async (label) => {
                const s = ctx.plugin((dCtx) => {
                    dCtx.provide("ephemeral", { who: () => label });
                });
                await s.disposeAsync();
            };

            ctx.effect(() => () => {
                scopeA.dispose();
            });
        },
    };

    await mountCompatPlugin({
        upContext: mockUpContext,
        pluginModule,
        pluginSpec: {
            name: "reentrant-test",
            interfaces: { svc: "compat.svc@1.0", ephemeral: "compat.ephemeral@1.0" },
        },
        config: {},
    });

    // After initial activation: core MUST be bound to B (not stale A)
    assert.equal(activeCoreServices.get("compat.svc@1.0")?.who(), "B");
    assert.deepEqual(exportedLog, [
        "core-provide:compat.svc@1.0:A",
        "core-dispose:compat.svc@1.0",
        "core-provide:compat.svc@1.0:B",
    ]);

    // Re-entrant withdraw of B (watcher immediately provides C) -> core MUST end up bound to C
    exportedLog.length = 0;
    await triggerReentryWithdraw();
    // Wait a tick for async export queue tail
    await new Promise((r) => setTimeout(r, 10));
    assert.equal(activeCoreServices.get("compat.svc@1.0")?.who(), "C");
    assert.deepEqual(exportedLog, [
        "core-dispose:compat.svc@1.0",
        "core-provide:compat.svc@1.0:A",
        "core-dispose:compat.svc@1.0",
        "core-provide:compat.svc@1.0:C",
    ]);

    // Post-activation dynamic registrations must work cleanly without retaining Promises
    for (let i = 0; i < 20; i++) {
        await triggerDynamicCycle(`dyn-${i}`);
    }
    assert.equal(activeCoreServices.has("compat.ephemeral@1.0"), false);

    // Master teardown cleans everything up
    for (const fn of masterDefers.reverse()) {
        await fn();
    }
    assert.equal(activeCoreServices.size, 0);
});
