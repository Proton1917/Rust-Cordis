import Lean.Data.Json
import CompatDispatch
import McpInteger
import ManifestCompatibility

open Cordis.CompatDispatch Cordis.McpInteger

private def jsInsert : End → String
  | .front => "unshift"
  | .back => "push"

private def jsVisit : Visit → String
  | .call => "yield entry.listener;"
  | .skip => ""

private def jsClaim : Claim → String
  | .reject => "throw new Error(\"next() called multiple times\");"
  | .advance => "used = true;"

private def jsFrame : Frame String String String → String
  | .terminal term => term ++ " ? " ++ term ++ "(...(forwarded ?? [])) : (forwarded ?? args)[0]"
  | .withTail f k => f ++ ".call(this._proxy, ...(forwarded ?? args), " ++ k ++ ")"

private def jsJoin : Join → String
  | .allSettled => "Promise.allSettled"

private def js : String :=
  r#"// 由 formal/GenerateHostContracts.lean 生成。
function* liveSnapshot(bucket) {
    if (!bucket) return;
    for (const entry of [...bucket]) {
        if (entry.listener) "# ++ jsVisit (visit true) ++
    (if (jsVisit (visit false)).isEmpty then "" else " else " ++ jsVisit (visit false)) ++ r#"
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
                if (options === true || options?.prepend) bucket."# ++ jsInsert (placement true) ++ r#"(entry);
                else bucket."# ++ jsInsert (placement false) ++ r#"(entry);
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
            const results = await "# ++ jsJoin joinPolicy ++ r#"(Array.from(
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
                if (done) return "# ++ jsFrame (endFrame "terminal") ++ r#";
                let used = false;
                const next = (...values) => {
                    if (used) "# ++ jsClaim (claim true) ++ "\n                    " ++ jsClaim (claim false) ++ r#"
                    if (values.length) forwarded = values;
                    return dispatch();
                };
                return "# ++ jsFrame (listenerFrame "listener" "next") ++ r#";
            };
            return dispatch();
        }
    };
}
"#

private def rustGuard : Guard → String
  | .range => "    if !(BigDecimal::from(i64::MIN)..=BigDecimal::from(i64::MAX)).contains(&number) {\n        return Err(invalid());\n    }\n"
  | .integral => "    let number = number.normalized();\n    if number.fractional_digit_count() > 0 {\n        return Err(invalid());\n    }\n"

private def fieldName : Field → String | .a => "a" | .b => "b"
private def rustExpr : Expr → String
  | .input field => "i128::from(integer(args." ++ fieldName field ++ ", \"" ++ fieldName field ++ "\")?)"
  | .add l r => rustExpr l ++ " + " ++ rustExpr r

private def rust : String :=
  r#"// 由 formal/GenerateHostContracts.lean 生成。
use bigdecimal::{BigDecimal, ToPrimitive};
use super::{McpTool, ToolResult};
use cordis_sdk::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

#[derive(Deserialize)]
struct Arguments<'a> {
    #[serde(borrow)]
    a: &'a RawValue,
    #[serde(borrow)]
    b: &'a RawValue,
}

fn integer(raw: &RawValue, name: &str) -> Result<i64> {
    let invalid = || Error::new(2, format!("参数 {name} 需要有符号 64 位整数"));
    let number = raw.get().parse::<BigDecimal>().map_err(|_| invalid())?;
"# ++ String.join (guards.map rustGuard) ++ r#"    number.to_i64().ok_or_else(invalid)
}

#[derive(Serialize)]
struct SumResult {
    sum: i128,
    provider: &'static str,
}

pub(super) struct RustSumTool;

#[cordis_sdk::interface]
impl McpTool for RustSumTool {
    async fn invoke(&self, arguments_json: &str) -> Result<ToolResult> {
        let args: Arguments = serde_json::from_str(arguments_json)
            .map_err(|error| Error::new(2, format!("无效参数 JSON：{error}")))?;
        let result = SumResult { sum: "# ++ rustExpr expression ++ r#", provider: "rust-native" };
        Ok(ToolResult {
            content_json: serde_json::to_string(&result).map_err(|error| Error::new(1, error.to_string()))?,
            is_error: false,
        })
    }
}
"#

open Lean in
private def sumVectors : IO Unit := do
  let arguments := [r#"{"a":19,"b":23}"#, r#"{"a":19.0,"b":23}"#,
    r#"{"a":9007199254740993.0,"b":1e0}"#, r#"{"a":-9223372036854775808,"b":-1}"#,
    r#"{"a":9223372036854775807,"b":9223372036854775807}"#, r#"{"a":19}"#,
    r#"{"a":19.000000000000000001,"b":23}"#, r#"{"a":9223372036854775808,"b":0}"#]
  let cases ← arguments.zipIdx.mapM fun (raw, i) => do
    let obj ← IO.ofExcept (Json.parse raw)
    let field := fun name => ((obj.getObjVal? name).bind Json.getNum?).toOption
    let value := sum (field "a") (field "b")
    let id := 100 + i
    let wire := "{\"jsonrpc\":\"2.0\",\"id\":" ++ toString id ++
      ",\"method\":\"tools/call\",\"params\":{\"name\":\"rust_sum\",\"arguments\":" ++ raw ++ "}}"
    return Json.mkObj [("id", toJson id), ("request", toJson wire), ("sum", toJson (value.map toString))]
  IO.println (toJson cases).compress

private def nativeRule : Cordis.ManifestCompatibility.Rule → String
  | .name => r#"    if let Some(declared) = declared_name && declared != name {
        return Err(invalid(format!("原生插件名称冲突：清单为 {declared}，动态库为 {name}")));
    }
"#
  | .version => r#"    if let Some(pinned) = pinned_version && pinned != version {
        return Err(invalid(format!("插件 {name} 版本冲突：清单为 {pinned}，动态库为 {version}")));
    }
"#
  | .range => r#"    if let Some(range) = requirement && !range.matches(&actual) {
        return Err(invalid(format!("插件 {name} 需要版本 {range}，动态库为 {version}")));
    }
"#

private def manifestPolicy : String :=
  r#"// 由 formal/GenerateHostContracts.lean 生成。
use super::invalid;
use std::io;

pub fn resolve_native_identity<'a>(
    declared_name: Option<&str>,
    pinned_version: Option<&str>,
    requirement: Option<&semver::VersionReq>,
    name: &'a str,
    version: &'a str,
) -> io::Result<(&'a str, &'a str)> {
    let actual = semver::Version::parse(version).map_err(|e| invalid(e.to_string()))?;
"# ++ String.join (Cordis.ManifestCompatibility.rules.map nativeRule) ++ r#"    Ok((name, version))
}

pub fn process_protocol(declared: Option<i64>) -> io::Result<u32> {
    const SUPPORTED: u32 = "# ++ toString Cordis.ManifestCompatibility.protocol ++ r#";
    let version = declared.unwrap_or(i64::from(SUPPORTED));
    if version == i64::from(SUPPORTED) {
        Ok(SUPPORTED)
    } else {
        Err(invalid(format!("进程插件声明 UP/{version}，此运行时支持 UP/{SUPPORTED}")))
    }
}
"#

def main (args : List String) : IO UInt32 := do
  match args with
  | ["events"] => IO.print js; return 0
  | ["sum"] => IO.print rust; return 0
  | ["sum-cases"] => sumVectors; return 0
  | ["manifest"] => IO.print manifestPolicy; return 0
  | _ => IO.eprintln "usage: GenerateHostContracts.lean events|sum|sum-cases|manifest"; return 2
