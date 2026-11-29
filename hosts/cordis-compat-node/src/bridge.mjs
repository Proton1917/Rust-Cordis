/**
 * ADR-0050 / E3-C2: Bidirectional UP/1 <-> JS Cordis dynamic service bridge.
 *
 * - Projects Rust/Python UP/1 services into JS `ctx.<name>` as ergonomic async Proxy objects.
 * - Exports JS `Service` / object methods provided via `ctx.provide(...)` to Rust/Python over UP/1.
 * - Maps JS `ctx.effect(...)` cleanups to Rust core UP/1 `context.effect` + `scope.defer` so
 *   Rust core remains the single owner of lifecycle timing and LIFO teardown.
 */

import { Context } from "./cordis.mjs";

export class DynamicTagged {
    constructor(tag, value) {
        this.tag = tag;
        this.value = value;
    }
}

function toSnakeCase(name) {
    return name.replace(/[A-Z]/g, (ch) => `_${ch.toLowerCase()}`);
}

function toCamelCase(name) {
    return name.replace(/_([a-z])/g, (_m, ch) => ch.toUpperCase());
}

function normalizeIncomingValue(value) {
    if (value instanceof Map) {
        const obj = {};
        for (const [k, v] of value.entries()) {
            obj[String(k)] = normalizeIncomingValue(v);
        }
        return obj;
    }
    if (Array.isArray(value)) {
        return value.map(normalizeIncomingValue);
    }
    return value;
}

/**
 * Discover callable methods from a JS service object and its prototype chain.
 */
export function discoverServiceMethods(provider) {
    const methods = new Set();
    const skip = new Set(["constructor", "start", "stop", "then", "catch", "finally"]);
    let proto = provider;
    while (proto && proto !== Object.prototype) {
        for (const key of Object.getOwnPropertyNames(proto)) {
            if (skip.has(key) || key.startsWith("_")) continue;
            if (typeof provider[key] === "function") {
                methods.add(key);
                const snake = toSnakeCase(key);
                if (snake !== key) methods.add(snake);
            }
        }
        proto = Object.getPrototypeOf(proto);
    }
    return [...methods];
}

/**
 * Construct a UP/1 Binding compatible with `cordis-sdk`'s `Service` and `Remote`
 * for dynamic JS <-> Rust/Python method invocation.
 */
export function createDynamicBinding(interfaceName, methods = []) {
    return {
        Tagged: DynamicTagged,
        SCHEMA: {
            services: [
                {
                    interface: interfaceName,
                    class: "DynamicCompat",
                    methods: methods.map((name) => ({ name })),
                },
            ],
        },
        async dispatch(provider, _transport, _iface, method, args) {
            const fn =
                typeof provider[method] === "function"
                    ? provider[method]
                    : typeof provider[toCamelCase(method)] === "function"
                      ? provider[toCamelCase(method)]
                      : typeof provider[toSnakeCase(method)] === "function"
                        ? provider[toSnakeCase(method)]
                        : null;
            if (!fn) {
                throw new Error(`JS service ${interfaceName} has no method '${method}'`);
            }
            const normalizedArgs = args.map(normalizeIncomingValue);
            return await fn.apply(provider, normalizedArgs);
        },
    };
}

/**
 * Wrap a UP/1 `Remote` handle in a JS Proxy so original JS plugins call
 * `await ctx.kv.get("key")` or `await ctx.kv.put("key", bytes)` naturally.
 */
export function createRemoteProxy(remote, interfaceName) {
    return new Proxy(
        {},
        {
            get(_target, prop) {
                if (prop === "then" || prop === "catch" || prop === "finally" || typeof prop === "symbol") {
                    return undefined;
                }
                if (prop === "$interface") return interfaceName;
                if (prop === "$close") return () => remote.close();
                return async (...args) => {
                    const wireMethod = toSnakeCase(String(prop));
                    const raw = await remote.invoke(interfaceName, wireMethod, args, true);
                    return normalizeIncomingValue(raw);
                };
            },
        },
    );
}

/**
 * Resolve a logical JS service name (e.g. "kv") to a versioned UP/1 interface
 * name (e.g. "kv@1.0" or "compat.foo@1.0") using the component interface map.
 */
export function resolveInterfaceName(logicalName, interfaceMap = {}) {
    if (interfaceMap && interfaceMap[logicalName]) {
        return interfaceMap[logicalName];
    }
    if (logicalName.includes("@")) {
        return logicalName;
    }
    return `compat.${logicalName}@1.0`;
}

/**
 * Bridge an UP/1 `Context` to an authentic upstream JS `Context` for one component activation.
 */
export async function mountCompatPlugin({
    upContext,
    pluginModule,
    pluginSpec,
    config,
}) {
    const interfaceMap = pluginSpec.interfaces ?? {};
    const remoteHandles = [];
    const jsCleanups = [];
    /** @type {Map<string, { effect: any, value: any }>} */
    const activeExports = new Map();
    /** @type {Map<string, Promise<void>>} */
    const exportQueues = new Map();
    /** @type {Array<Promise<void>> | null} */
    let pendingInitial = [];
    let tearingDown = false;

    const enqueueExport = (iface, task) => {
        const prev = exportQueues.get(iface) ?? Promise.resolve();
        const next = prev.catch(() => {}).then(task);
        exportQueues.set(iface, next);
        const releaseQueue = () => {
            if (exportQueues.get(iface) === next) {
                exportQueues.delete(iface);
            }
        };
        next.then(releaseQueue, releaseQueue);
        return next;
    };

    const syncExport = (logicalName, nextValue, realm) => {
        // Only default-realm services are exported across UP/1.
        if (realm && realm !== "default") return Promise.resolve();
        const iface = resolveInterfaceName(logicalName, interfaceMap);
        return enqueueExport(iface, async () => {
            const current = activeExports.get(iface);
            if (!tearingDown && current && Object.is(current.value, nextValue)) {
                return;
            }
            if (current) {
                activeExports.delete(iface);
                try {
                    await current.effect.dispose();
                } catch {
                    // Component context may already be shutting down in core.
                }
                current.effect.close();
            }
            if (tearingDown || nextValue === undefined) {
                return;
            }
            const methods = discoverServiceMethods(nextValue);
            if (methods.length === 0) return;
            const binding = createDynamicBinding(iface, methods);
            const effect = await upContext.effect(async (scope) => {
                await scope.provide(iface, nextValue, binding, false);
            }, `compat-provide:${iface}`);
            activeExports.set(iface, { effect, value: nextValue });
        });
    };

    // Register a master UP/1 effect owned by Rust core so core drives LIFO teardown on
    // dependency withdrawal, hot-replacement, or shutdown.
    let jsRootContext = null;
    await upContext.effect(async (scope) => {
        await scope.defer(async () => {
            tearingDown = true;
            if (jsRootContext) {
                await jsRootContext.disposeAsync();
            }
            await Promise.allSettled([...exportQueues.values()]);
            for (const entry of activeExports.values()) {
                entry.effect.close();
            }
            activeExports.clear();
            for (const cleanup of jsCleanups.splice(0).reverse()) {
                await cleanup();
            }
            for (const remote of remoteHandles.splice(0).reverse()) {
                remote.close();
            }
        });
    }, `compat:${pluginSpec.name}`);

    function publish(logicalName, value, realm) {
        const op = syncExport(logicalName, value, realm);
        if (pendingInitial !== null) {
            pendingInitial.push(op);
        } else {
            // 同步登记的异步导出错误交给本组件的错误监听器。
            op.catch(error => {
                console.error(`[cordis-compat-node] ${pluginSpec.name} ${logicalName}:`, error);
                return jsRootContext.parallel("internal/error", error);
            }).catch(console.error);
        }
        return op;
    }

    const bridge = {
        onProvide: publish,
        onWithdraw(logicalName, _value, realm, nextActive) {
            return publish(logicalName, nextActive, realm);
        },
        onEffect(cleanup) {
            jsCleanups.push(cleanup);
        },
        onEmit() {
            // Intra-host synchronous emit stays in Node; explicit UP/1 events bridged via emit().
        },
    };

    jsRootContext = new Context(config ?? {}, {
        bridge,
        label: `compat-root:${pluginSpec.name}`,
    });

    // Project every declared UP/1 injected service as `ctx.<logicalName>` async Proxy.
    const injectEntries = Object.entries(pluginSpec.inject ?? {});
    for (const [logicalName, spec] of injectEntries) {
        const required = typeof spec === "boolean" ? spec : spec?.required !== false;
        const iface =
            typeof spec === "object" && spec?.interface
                ? spec.interface
                : resolveInterfaceName(logicalName, interfaceMap);
        try {
            const binding = createDynamicBinding(iface, []);
            const remote = await upContext.getDynamic(iface, binding);
            remoteHandles.push(remote);
            const proxy = createRemoteProxy(remote, iface);
            jsRootContext.set(logicalName, proxy);
        } catch (err) {
            if (required) throw err;
        }
    }

    // Apply the original JS plugin (default export, Service subclass, or module { apply }).
    const target =
        typeof pluginModule.default === "function" ||
        (pluginModule.default && typeof pluginModule.default.apply === "function")
            ? pluginModule.default
            : pluginModule;

    if (typeof target === "function" && target.prototype?.constructor === target) {
        jsRootContext.plugin(target, config ?? {});
    } else if (typeof target === "function") {
        await target(jsRootContext, config ?? {});
    } else if (target && typeof target.apply === "function") {
        await target.apply(jsRootContext, config ?? {});
    } else {
        throw new Error(`Compat plugin '${pluginSpec.name}' exports neither default function/Service nor apply()`);
    }

    // Wait for all JS-provided/withdrawn services during initial activation to settle,
    // then release pendingInitial so subsequent dynamic registrations do not retain Promises.
    try {
        while (pendingInitial && pendingInitial.length > 0) {
            const batch = pendingInitial.splice(0);
            await Promise.all(batch);
        }
    } finally {
        pendingInitial = null;
    }
}
