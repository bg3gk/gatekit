//! Lossless decimal/0x integer parsing shared by CLI, scalar encoding and nested API addresses.
use crate::Result;
use serde::{Deserialize, Deserializer, de::Error};
pub fn unsigned(value: &str) -> Result<u64> {
    Ok(
        if let Some(hex) = value
            .strip_prefix("0x")
            .or_else(|| value.strip_prefix("0X"))
        {
            u64::from_str_radix(hex, 16)?
        } else {
            value.parse()?
        },
    )
}
pub fn signed(value: &str) -> Result<i64> {
    let (negative, magnitude) = value
        .strip_prefix('-')
        .map_or((false, value), |s| (true, s));
    if let Some(hex) = magnitude
        .strip_prefix("0x")
        .or_else(|| magnitude.strip_prefix("0X"))
    {
        let magnitude = i128::from_str_radix(hex, 16)?;
        Ok(if negative { -magnitude } else { magnitude }.try_into()?)
    } else {
        Ok(value.parse()?)
    }
}
pub fn u64_value<'de, D: Deserializer<'de>>(deserializer: D) -> std::result::Result<u64, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    if let Some(number) = value.as_u64() {
        return Ok(number);
    }
    value
        .as_str()
        .ok_or_else(|| D::Error::custom("unsigned integer or decimal/0x string required"))
        .and_then(|s| unsigned(s).map_err(D::Error::custom))
}
pub fn i64_value<'de, D: Deserializer<'de>>(deserializer: D) -> std::result::Result<i64, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    if let Some(number) = value.as_i64() {
        return Ok(number);
    }
    value
        .as_str()
        .ok_or_else(|| D::Error::custom("signed integer or decimal/0x string required"))
        .and_then(|s| signed(s).map_err(D::Error::custom))
}
pub fn usize_value<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<usize, D::Error> {
    u64_value(deserializer)?
        .try_into()
        .map_err(D::Error::custom)
}

/// Opt-in wire view for consumers whose JSON numbers use IEEE-754 doubles.
/// Stored sessions/artifacts keep their existing exact JSON integer representation.
pub fn lossless_wire(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Number(n) => {
            let unsafe_integer = n.as_u64().is_some_and(|n| n > 9_007_199_254_740_991)
                || n.as_i64().is_some_and(|n| n < -9_007_199_254_740_991);
            if unsafe_integer {
                *value = serde_json::Value::String(n.to_string());
            }
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(lossless_wire),
        serde_json::Value::Object(fields) => fields.values_mut().for_each(lossless_wire),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wire_view_preserves_unsafe_integer_precision_without_changing_floats() {
        let mut value = serde_json::json!({"large":u64::MAX,"negative":i64::MIN,"safe":9007199254740991u64,"float":1.5,"nested":[9007199254740992u64]});
        lossless_wire(&mut value);
        assert_eq!(value["large"], "18446744073709551615");
        assert_eq!(value["negative"], "-9223372036854775808");
        assert_eq!(value["safe"].as_u64(), Some(9007199254740991));
        assert_eq!(value["float"].as_f64(), Some(1.5));
        assert_eq!(value["nested"][0], "9007199254740992");
    }
}
