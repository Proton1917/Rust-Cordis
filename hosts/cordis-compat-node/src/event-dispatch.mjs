// 由 formal/GenerateHostContracts.lean 生成。
function* liveSnapshot(bucket) {
    if (!bucket) return;
    for (const entry of [...bucket]) {
        if (entry.listener) yield entry.listener;
    }
}

export function eventContext(observeDetached, bridgeKey) {
    return class {
        on(event, listener, options) {
            return this.effect(() => {
                const store = this._store.listeners;
                let bucket = store.get(event);
                if (!bucket) store.set(event, bucket = []);
                const entry = { listener };
                if (options === true || options?.prepend) bucket.unshift(entry);
                else bucket.push(entry);
                return () => {
                    entry.listener = null;
                    bucket.splice(bucket.indexOf(entry), 1);
                    if (!bucket.length) store.delete(event);
                };
            });
        }

        once(event, listener, options) {
            const dispose = this.on(event, function (...args) {
                dispose();
                return listener.apply(this, args);
            }, options);
            return dispose;
        }

        emit(event, ...args) {
            for (const listener of liveSnapshot(this._store.listeners.get(event))) {
                observeDetached(this, listener.apply(this._proxy, args), event);
            }
            this[bridgeKey]?.onEmit?.(event, args);
        }

        async parallel(event, ...args) {
            const bucket = this._store.listeners.get(event);
            if (!bucket) return;
            const results = await Promise.allSettled(Array.from(
                liveSnapshot(bucket), async listener => listener.apply(this._proxy, args),
            ));
            const errors = results.filter(result => result.status === "rejected").map(result => result.reason);
            if (errors.length) {
                const label = typeof event === "symbol" ? String(event) : `"${event}"`;
                throw new AggregateError(errors, `one or more listeners of event ${label} failed`);
            }
        }

        waterfall(event, ...args) {
            const terminal = typeof args.at(-1) === "function" ? args.pop() : undefined;
            const cursor = liveSnapshot(this._store.listeners.get(event));
            let forwarded;
            const dispatch = () => {
                const {done, value: listener} = cursor.next();
                if (done) return terminal ? terminal(...(forwarded ?? [])) : (forwarded ?? args)[0];
                let used = false;
                const next = (...values) => {
                    if (used) throw new Error("next() called multiple times");
                    used = true;
                    if (values.length) forwarded = values;
                    return dispatch();
                };
                return listener.call(this._proxy, ...(forwarded ?? args), next);
            };
            return dispatch();
        }
    };
}
