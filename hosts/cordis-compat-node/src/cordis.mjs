/**
 * ADR-0050 / E3-C1: Upstream JavaScript Cordis API compatibility layer.
 *
 * Provides authentic upstream JS semantics within the Node host:
 * - Context (Proxy-backed service access, scope inheritance, isolate, intercept)
 * - Service base class (static name/inject, start/stop lifecycle, auto-provide)
 * - ctx.plugin / ctx.inject / ctx.provide / ctx.effect (strict LIFO cleanup)
 * - ctx.on / ctx.once / ctx.emit / ctx.parallel / ctx.waterfall (sync next() chain)
 *
 * When bound to an UP/1 bridge (see bridge.mjs), lifecycle effects, cross-language
 * service proxies, service exports, isolation, and interception synchronize with
 * the Rust-cordis core.
 */

export const kBridge = Symbol("cordis.compat.bridge");
export const kScope = Symbol("cordis.compat.scope");
export const kRoot = Symbol("cordis.compat.root");

const RESERVED_KEYS = new Set([
    "root",
    "parent",
    "config",
    "state",
    "scope",
    "plugin",
    "inject",
    "provide",
    "effect",
    "on",
    "once",
    "emit",
    "parallel",
    "waterfall",
    "isolate",
    "intercept",
    "dispose",
    "get",
    "set",
    "then",
    "catch",
    "finally",
    "toJSON",
    "valueOf",
    "toString",
]);

function normalizeInject(inject) {
    if (!inject) return { required: [], optional: [] };
    if (Array.isArray(inject)) {
        return { required: [...inject], optional: [] };
    }
    const required = [];
    const optional = [];
    for (const [key, value] of Object.entries(inject)) {
        if (value === true || (value && typeof value === "object" && value.required !== false)) {
            required.push(key);
        } else {
            optional.push(key);
        }
    }
    return { required, optional };
}

class EffectScope {
    constructor(ctx, parent = null, label = "effect-scope") {
        this.ctx = ctx;
        this.parent = parent;
        this.label = label;
        this.disposables = [];
        this.children = new Set();
        this.disposed = false;
        this.active = true;
        if (parent) {
            parent.children.add(this);
        }
    }

    add(cleanup) {
        if (typeof cleanup !== "function") return () => {};
        if (this.disposed) {
            cleanup();
            return () => {};
        }
        this.disposables.push(cleanup);
        return () => {
            const idx = this.disposables.lastIndexOf(cleanup);
            if (idx !== -1) this.disposables.splice(idx, 1);
        };
    }

    async disposeAsync() {
        if (this.disposed) return;
        this.disposed = true;
        this.active = false;
        if (this.parent) {
            this.parent.children.delete(this);
        }
        // Strict LIFO: dispose child scopes in reverse registration order first, then own effects.
        const childList = [...this.children].reverse();
        this.children.clear();
        for (const child of childList) {
            await child.disposeAsync();
        }
        const own = this.disposables.splice(0).reverse();
        for (const cleanup of own) {
            await cleanup();
        }
    }

    dispose() {
        if (this.disposed) return;
        this.disposed = true;
        this.active = false;
        if (this.parent) {
            this.parent.children.delete(this);
        }
        const childList = [...this.children].reverse();
        this.children.clear();
        for (const child of childList) {
            child.dispose();
        }
        const own = this.disposables.splice(0).reverse();
        for (const cleanup of own) {
            cleanup();
        }
    }
}

class RegistryStore {
    constructor() {
        /** @type {Map<string, Map<string, Array<{ token: symbol, value: any }>>>} realm -> (serviceName -> live stack) */
        this.realms = new Map();
        /** @type {Map<string, Set<Function>>} eventName -> listeners */
        this.listeners = new Map();
        /** @type {Set<() => void>} */
        this.serviceWatchers = new Set();
    }

    realmMap(realm = "default") {
        let map = this.realms.get(realm);
        if (!map) {
            map = new Map();
            this.realms.set(realm, map);
        }
        return map;
    }

    getService(name, realm = "default") {
        const stack = this.realms.get(realm)?.get(name);
        if (stack && stack.length > 0) return stack[stack.length - 1].value;
        if (realm !== "default") return undefined;
        const fallback = this.realms.get("default")?.get(name);
        return fallback && fallback.length > 0 ? fallback[fallback.length - 1].value : undefined;
    }

    _notify(name, realm) {
        for (const watcher of [...this.serviceWatchers]) {
            watcher(name, realm);
        }
    }

    /** Direct non-scoped assignment (used for root remote projections or manual ctx.set). */
    setService(name, value, realm = "default") {
        const map = this.realmMap(realm);
        if (value === undefined) {
            map.delete(name);
        } else {
            map.set(name, [{ token: Symbol(`set:${name}`), value }]);
        }
        this._notify(name, realm);
    }

    /** Push a live scoped provider entry without firing watchers yet; caller notifies after bridge sync. */
    pushEntry(name, value, realm = "default") {
        const map = this.realmMap(realm);
        const prevActive = this.getService(name, realm);
        const entry = { token: Symbol(`provide:${name}`), value };
        let stack = map.get(name);
        if (!stack) {
            stack = [];
            map.set(name, stack);
        }
        stack.push(entry);
        const nextActive = stack[stack.length - 1].value;
        return { token: entry.token, prevActive, nextActive };
    }

    /** Push and immediately notify watchers. */
    pushService(name, value, realm = "default") {
        const result = this.pushEntry(name, value, realm);
        this._notify(name, realm);
        return result;
    }

    /** Remove a specific provider entry by token without firing watchers yet; caller notifies after bridge sync. */
    removeEntry(name, token, realm = "default") {
        const map = this.realms.get(realm);
        if (!map) return { changed: false, prevActive: undefined, nextActive: undefined };
        const stack = map.get(name);
        if (!stack) return { changed: false, prevActive: undefined, nextActive: undefined };
        const prevActive = stack.length > 0 ? stack[stack.length - 1].value : undefined;
        const idx = stack.findIndex((item) => item.token === token);
        if (idx === -1) return { changed: false, prevActive, nextActive: prevActive };
        stack.splice(idx, 1);
        if (stack.length === 0) {
            map.delete(name);
        }
        const nextActive = stack.length > 0 ? stack[stack.length - 1].value : undefined;
        const changed = !Object.is(prevActive, nextActive);
        return { changed, prevActive, nextActive };
    }

    /** Remove and notify watchers if active provider changed. */
    removeService(name, token, realm = "default") {
        const result = this.removeEntry(name, token, realm);
        if (result.changed) {
            this._notify(name, realm);
        }
        return result;
    }
}

export class Context {
    constructor(config = {}, options = {}) {
        const isRoot = !options.parent;
        this._store = isRoot ? new RegistryStore() : options.parent._store;
        this.root = isRoot ? null : options.parent.root;
        this.parent = options.parent ?? null;
        this.config = config;
        this._isolations = new Map(options.isolations ?? (options.parent ? options.parent._isolations : []));
        this._interceptions = new Map(options.interceptions ?? (options.parent ? options.parent._interceptions : []));
        this[kBridge] = options.bridge ?? (options.parent ? options.parent[kBridge] : null);
        this[kScope] = options.scope ?? new EffectScope(this, options.parent ? options.parent[kScope] : null, options.label ?? "root");
        this.scope = this[kScope];
        this.state = {
            get active() {
                return !this._scope.disposed;
            },
            _scope: this[kScope],
        };

        const proxy = new Proxy(this, {
            get(target, prop, receiver) {
                if (typeof prop === "symbol" || prop in target || RESERVED_KEYS.has(prop)) {
                    const value = Reflect.get(target, prop, receiver);
                    return typeof value === "function" ? value.bind(receiver) : value;
                }
                return target.get(prop);
            },
            set(target, prop, value, receiver) {
                if (typeof prop === "symbol" || prop in target || RESERVED_KEYS.has(prop)) {
                    return Reflect.set(target, prop, value, receiver);
                }
                target.set(prop, value);
                return true;
            },
            has(target, prop) {
                if (prop in target) return true;
                if (typeof prop === "string") {
                    return target.get(prop) !== undefined;
                }
                return false;
            },
        });

        if (isRoot) {
            this.root = proxy;
        }
        this._proxy = proxy;
        return proxy;
    }

    _realmFor(name) {
        return this._isolations.get(name) ?? "default";
    }

    _derive(options = {}) {
        return new Context(options.config ?? this.config, {
            parent: this,
            scope: options.scope ?? this[kScope],
            isolations: options.isolations,
            interceptions: options.interceptions,
            bridge: options.bridge ?? this[kBridge],
            label: options.label,
        });
    }

    get(name) {
        const realm = this._realmFor(name);
        const value = this._store.getService(name, realm);
        if (value !== undefined) {
            const intercept = this._interceptions.get(name);
            if (value && typeof value === "object" && typeof value[Symbol.for("cordis.caller")] === "function") {
                return value[Symbol.for("cordis.caller")](this._proxy, intercept);
            }
            return value;
        }
        return undefined;
    }

    set(name, value) {
        const realm = this._realmFor(name);
        this._store.setService(name, value, realm);
        return this._proxy;
    }

    /**
     * Register a service into the current realm and effect scope.
     * Mutates the live-provider stack, registers cleanup, enqueues the bridge transition BEFORE
     * firing synchronous watchers so re-entrant provide/withdraw preserves exact causal order
     * for both local and cross-language callers.
     */
    provide(name, value, immediate = false) {
        const realm = this._realmFor(name);
        const bridge = this[kBridge];
        let token = null;
        const shouldPush = value !== undefined || immediate;
        if (shouldPush) {
            const pushed = this._store.pushEntry(name, value, realm);
            token = pushed.token;
        }
        this[kScope].add(() => {
            if (token === null) return;
            const currentToken = token;
            token = null;
            const { changed, nextActive } = this._store.removeEntry(name, currentToken, realm);
            if (!changed) return;
            const withdrawOp =
                bridge && typeof bridge.onWithdraw === "function"
                    ? bridge.onWithdraw(name, value, realm, nextActive)
                    : undefined;
            this._store._notify(name, realm);
            return withdrawOp;
        });
        if (shouldPush) {
            if (bridge && value !== undefined && typeof bridge.onProvide === "function") {
                bridge.onProvide(name, value, realm);
            }
            this._store._notify(name, realm);
        }
        return this._proxy;
    }

    /**
     * Register an effect bound to the current scope; returned cleanup runs in strict LIFO order.
     */
    effect(callback) {
        if (this[kScope].disposed) return () => {};
        let cleanup;
        const runCleanup = () => {
            if (typeof cleanup === "function") {
                const fn = cleanup;
                cleanup = undefined;
                return fn();
            }
        };
        const remove = this[kScope].add(runCleanup);
        const bridge = this[kBridge];
        const result = callback(this._proxy);
        if (typeof result === "function") {
            cleanup = result;
            if (bridge && typeof bridge.onEffect === "function") {
                bridge.onEffect(() => {
                    remove();
                    return runCleanup();
                });
            }
        } else if (result && typeof result.then === "function") {
            result.then((resolved) => {
                if (typeof resolved === "function") {
                    if (this[kScope].disposed) {
                        resolved();
                    } else {
                        cleanup = resolved;
                    }
                }
            });
        }
        return () => {
            remove();
            return runCleanup();
        };
    }

    /**
     * Register a child plugin (function, plugin object, or Service subclass) in a child effect scope.
     */
    plugin(plugin, config) {
        const childScope = new EffectScope(
            this,
            this[kScope],
            typeof plugin === "function" ? plugin.name || "anonymous-plugin" : plugin?.name || "plugin",
        );
        const childCtx = this._derive({ config, scope: childScope });

        const applyFn = (targetCtx) => {
            if (typeof plugin === "function") {
                if (plugin.prototype instanceof Service) {
                    const instance = new plugin(targetCtx, config);
                    targetCtx.provide(instance.name, instance, instance._immediate);
                    if (typeof instance.start === "function") {
                        const started = instance.start();
                        if (started && typeof started.then === "function") {
                            started.catch((err) => targetCtx.emit("internal/error", err));
                        }
                    }
                    return;
                }
                return plugin(targetCtx, config);
            }
            if (plugin && typeof plugin.apply === "function") {
                return plugin.apply(targetCtx, config);
            }
            throw new TypeError("Invalid Cordis plugin: expected function, Service class, or { apply }");
        };

        const injectSpec = plugin?.inject ?? plugin?.using;
        if (injectSpec) {
            childCtx.inject(injectSpec, (readyCtx) => applyFn(readyCtx));
        } else {
            applyFn(childCtx);
        }
        return childScope;
    }

    /**
     * Reactive dependency injection: runs callback when all required services are available,
     * and disposes its child scope in LIFO order whenever any required dependency disappears or changes.
     */
    inject(deps, callback) {
        const { required } = normalizeInject(deps);
        const outerScope = new EffectScope(this, this[kScope], `inject(${required.join(",")})`);
        let activeScope = null;
        let boundValues = null;

        const reconcile = () => {
            if (outerScope.disposed) return;
            const current = required.map((dep) => this.get(dep));
            const satisfied = current.every((val) => val !== undefined);
            if (!satisfied) {
                if (activeScope) {
                    const prev = activeScope;
                    activeScope = null;
                    boundValues = null;
                    prev.dispose();
                }
                return;
            }
            const unchanged =
                activeScope &&
                boundValues &&
                boundValues.length === current.length &&
                boundValues.every((v, i) => Object.is(v, current[i]));
            if (unchanged) return;
            if (activeScope) {
                const prev = activeScope;
                activeScope = null;
                boundValues = null;
                prev.dispose();
                if (outerScope.disposed) return;
            }
            // Re-read after disposing previous scope in case a cleanup re-entrantly updated services.
            const latest = required.map((dep) => this.get(dep));
            if (!latest.every((val) => val !== undefined)) return;
            if (
                activeScope &&
                boundValues &&
                boundValues.length === latest.length &&
                boundValues.every((v, i) => Object.is(v, latest[i]))
            ) {
                return;
            }
            boundValues = latest;
            activeScope = new EffectScope(this, outerScope, `inject-active(${required.join(",")})`);
            const activeCtx = this._derive({ scope: activeScope });
            if (typeof callback === "function") {
                callback(activeCtx);
            } else if (callback && typeof callback.apply === "function") {
                callback.apply(activeCtx, this.config);
            }
        };

        this._store.serviceWatchers.add(reconcile);
        outerScope.add(() => {
            this._store.serviceWatchers.delete(reconcile);
            if (activeScope) {
                const prev = activeScope;
                activeScope = null;
                prev.dispose();
            }
        });
        reconcile();
        return outerScope;
    }

    on(event, listener) {
        let bucket = this._store.listeners.get(event);
        if (!bucket) {
            bucket = new Set();
            this._store.listeners.set(event, bucket);
        }
        bucket.add(listener);
        const dispose = () => {
            bucket.delete(listener);
            if (bucket.size === 0) this._store.listeners.delete(event);
        };
        this[kScope].add(dispose);
        return dispose;
    }

    once(event, listener) {
        const dispose = this.on(event, (...args) => {
            dispose();
            return listener(...args);
        });
        return dispose;
    }

    emit(event, ...args) {
        const bucket = this._store.listeners.get(event);
        if (bucket) {
            for (const listener of [...bucket]) {
                listener.apply(this._proxy, args);
            }
        }
        const bridge = this[kBridge];
        if (bridge && typeof bridge.onEmit === "function") {
            bridge.onEmit(event, args);
        }
    }

    async parallel(event, ...args) {
        const bucket = this._store.listeners.get(event);
        if (!bucket) return;
        await Promise.all([...bucket].map((listener) => listener.apply(this._proxy, args)));
    }

    /**
     * Synchronous or async waterfall middleware chain with `next()` continuation
     * (authentic upstream JS Cordis intra-host semantics).
     */
    waterfall(event, ...args) {
        const bucket = this._store.listeners.get(event);
        const list = bucket ? [...bucket] : [];
        let index = 0;
        const dispatch = (...currentArgs) => {
            if (index >= list.length) {
                return currentArgs[0];
            }
            const listener = list[index++];
            return listener.apply(this._proxy, [...currentArgs, dispatch]);
        };
        return dispatch(...args);
    }

    isolate(name, label = Symbol(`realm:${name}`)) {
        const next = new Map(this._isolations);
        next.set(name, label);
        const bridge = this[kBridge];
        if (bridge && typeof bridge.onIsolate === "function") {
            bridge.onIsolate(name, typeof label === "string" ? label : null);
        }
        return this._derive({ isolations: next, label: `isolate(${name})` });
    }

    intercept(name, config) {
        const next = new Map(this._interceptions);
        const prev = next.get(name);
        const merged =
            prev && typeof prev === "object" && config && typeof config === "object"
                ? { ...prev, ...config }
                : config;
        next.set(name, merged);
        const bridge = this[kBridge];
        if (bridge && typeof bridge.onIntercept === "function") {
            bridge.onIntercept(name, merged);
        }
        return this._derive({ interceptions: next, label: `intercept(${name})` });
    }

    dispose() {
        return this[kScope].dispose();
    }

    async disposeAsync() {
        return this[kScope].disposeAsync();
    }
}

export class Service {
    constructor(ctx, name, immediate = false) {
        this.ctx = ctx;
        this.name = name ?? this.constructor.name;
        this.config = ctx.config;
        this._immediate = immediate;
        ctx.effect(() => () => {
            if (typeof this.stop === "function") {
                return this.stop();
            }
        });
    }

    [Symbol.for("cordis.caller")](callerCtx) {
        return Object.create(this, {
            ctx: { value: callerCtx, enumerable: true, configurable: true },
        });
    }

    start() {}
    stop() {}
}

export default Context;
