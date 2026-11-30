// 由 formal/GenerateHostContracts.lean 生成。
use super::{McpTool, ToolResult};
use bigdecimal::{BigDecimal, ToPrimitive};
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
    if !(BigDecimal::from(i64::MIN)..=BigDecimal::from(i64::MAX)).contains(&number) {
        return Err(invalid());
    }
    let number = number.normalized();
    if number.fractional_digit_count() > 0 {
        return Err(invalid());
    }
    number.to_i64().ok_or_else(invalid)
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
        let result = SumResult {
            sum: i128::from(integer(args.a, "a")?) + i128::from(integer(args.b, "b")?),
            provider: "rust-native",
        };
        Ok(ToolResult {
            content_json: serde_json::to_string(&result)
                .map_err(|error| Error::new(1, error.to_string()))?,
            is_error: false,
        })
    }
}
