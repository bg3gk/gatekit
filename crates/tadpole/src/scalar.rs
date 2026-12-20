//! Scalar encoding and numeric comparisons, with explicit non-finite float behavior.
use crate::{Result, error};
use serde::{Deserialize, Serialize};
#[derive(Copy, Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    U8,
    I8,
    U16,
    I16,
    U32,
    I32,
    U64,
    I64,
    F32,
    F64,
    Bool,
}
#[derive(Debug)]
enum Number {
    Unsigned(u64),
    Signed(i64),
    Float(f64),
    Bool(bool),
}
impl Kind {
    pub fn parse(name: &str) -> Result<Self> {
        Ok(match name {
            "u8" | "uint8" => Self::U8,
            "i8" | "int8" => Self::I8,
            "u16" | "uint16" => Self::U16,
            "i16" | "int16" => Self::I16,
            "u32" | "uint32" => Self::U32,
            "i32" | "int32" => Self::I32,
            "u64" | "uint64" => Self::U64,
            "i64" | "int64" => Self::I64,
            "f32" | "float" => Self::F32,
            "f64" | "double" => Self::F64,
            "bool" => Self::Bool,
            _ => return Err(error("type: u8/i8/u16/i16/u32/i32/u64/i64/f32/f64/bool")),
        })
    }
    pub fn width(self) -> usize {
        match self {
            Self::U8 | Self::I8 | Self::Bool => 1,
            Self::U16 | Self::I16 => 2,
            Self::U32 | Self::I32 | Self::F32 => 4,
            _ => 8,
        }
    }
    fn number(self, bytes: &[u8]) -> Result<Number> {
        if bytes.len() != self.width() {
            return Err(error("scalar byte width mismatch"));
        }
        Ok(match self {
            Self::U8 => Number::Unsigned(bytes[0] as u64),
            Self::I8 => Number::Signed(bytes[0] as i8 as i64),
            Self::U16 => Number::Unsigned(u16::from_le_bytes(bytes.try_into().unwrap()) as u64),
            Self::I16 => Number::Signed(i16::from_le_bytes(bytes.try_into().unwrap()) as i64),
            Self::U32 => Number::Unsigned(u32::from_le_bytes(bytes.try_into().unwrap()) as u64),
            Self::I32 => Number::Signed(i32::from_le_bytes(bytes.try_into().unwrap()) as i64),
            Self::U64 => Number::Unsigned(u64::from_le_bytes(bytes.try_into().unwrap())),
            Self::I64 => Number::Signed(i64::from_le_bytes(bytes.try_into().unwrap())),
            Self::F32 => Number::Float(f32::from_le_bytes(bytes.try_into().unwrap()) as f64),
            Self::F64 => Number::Float(f64::from_le_bytes(bytes.try_into().unwrap())),
            Self::Bool => Number::Bool(bytes[0] != 0),
        })
    }
    pub fn display(self, bytes: &[u8]) -> Result<String> {
        Ok(match self.number(bytes)? {
            Number::Unsigned(n) => n.to_string(),
            Number::Signed(n) => n.to_string(),
            Number::Float(n) => n.to_string(),
            Number::Bool(n) => n.to_string(),
        })
    }
    /// changed/unchanged compare bits; ordered comparisons are numeric, NaN is unordered.
    pub fn compare(self, before: &[u8], after: &[u8], mode: &str) -> Result<bool> {
        if before.len() != self.width() || after.len() != self.width() {
            return Err(error("scalar comparison width mismatch"));
        }
        if mode == "changed" {
            return Ok(before != after);
        }
        if mode == "unchanged" {
            return Ok(before == after);
        }
        let comparison = match (self.number(before)?, self.number(after)?) {
            (Number::Unsigned(a), Number::Unsigned(b)) => b.partial_cmp(&a),
            (Number::Signed(a), Number::Signed(b)) => b.partial_cmp(&a),
            (Number::Float(a), Number::Float(b)) => b.partial_cmp(&a),
            (Number::Bool(a), Number::Bool(b)) => b.partial_cmp(&a),
            _ => unreachable!(),
        };
        match mode {
            "equal" => Ok(comparison == Some(std::cmp::Ordering::Equal)),
            "not_equal" => Ok(comparison != Some(std::cmp::Ordering::Equal)),
            "increased" => Ok(comparison == Some(std::cmp::Ordering::Greater)),
            "decreased" => Ok(comparison == Some(std::cmp::Ordering::Less)),
            _ => Err(error("comparison: changed/unchanged/increased/decreased")),
        }
    }
    pub fn encode(self, value: &str) -> Result<Vec<u8>> {
        Ok(match self {
            Self::U8 => u8::try_from(crate::numbers::unsigned(value)?)?
                .to_le_bytes()
                .to_vec(),
            Self::I8 => i8::try_from(crate::numbers::signed(value)?)?
                .to_le_bytes()
                .to_vec(),
            Self::U16 => u16::try_from(crate::numbers::unsigned(value)?)?
                .to_le_bytes()
                .to_vec(),
            Self::I16 => i16::try_from(crate::numbers::signed(value)?)?
                .to_le_bytes()
                .to_vec(),
            Self::U32 => u32::try_from(crate::numbers::unsigned(value)?)?
                .to_le_bytes()
                .to_vec(),
            Self::I32 => i32::try_from(crate::numbers::signed(value)?)?
                .to_le_bytes()
                .to_vec(),
            Self::U64 => crate::numbers::unsigned(value)?.to_le_bytes().to_vec(),
            Self::I64 => crate::numbers::signed(value)?.to_le_bytes().to_vec(),
            Self::F32 => value.parse::<f32>()?.to_le_bytes().to_vec(),
            Self::F64 => value.parse::<f64>()?.to_le_bytes().to_vec(),
            Self::Bool => vec![match value {
                "true" | "1" => 1,
                "false" | "0" => 0,
                _ => return Err(error("bool value must be true/false/1/0")),
            }],
        })
    }
}
pub fn encode(kind: &str, value: &str) -> Result<Vec<u8>> {
    match kind {
        "utf8" => Ok(value.as_bytes().to_vec()),
        "utf16" => Ok(value.encode_utf16().flat_map(u16::to_le_bytes).collect()),
        _ => Kind::parse(kind)?.encode(value),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scalar() {
        assert_eq!(encode("i32", "-1").unwrap(), vec![255; 4]);
        assert_eq!(encode("f32", "1.5").unwrap(), 1.5f32.to_le_bytes());
        assert_eq!(encode("utf16", "\u{042f}").unwrap(), vec![0x2f, 4]);
        assert!(encode("u8", "256").is_err());
        assert_eq!(encode("u16", "0xff00").unwrap(), vec![0, 255]);
        assert_eq!(
            encode("i64", "-0x8000000000000000").unwrap(),
            i64::MIN.to_le_bytes()
        );
        assert!(encode("i8", "-0x81").is_err());
        assert!(encode("i16", "0xffff").is_err());
    }
    #[test]
    fn signed_and_float_ordering() {
        assert!(
            Kind::I32
                .compare(&(-1i32).to_le_bytes(), &0i32.to_le_bytes(), "increased")
                .unwrap()
        );
        assert!(
            !Kind::U32
                .compare(&(-1i32).to_le_bytes(), &0i32.to_le_bytes(), "increased")
                .unwrap()
        );
        assert!(
            Kind::F32
                .compare(&1.5f32.to_le_bytes(), &2.0f32.to_le_bytes(), "increased")
                .unwrap()
        );
        let nan = f32::NAN.to_le_bytes();
        assert!(!Kind::F32.compare(&nan, &nan, "increased").unwrap());
        assert!(Kind::F32.compare(&nan, &nan, "unchanged").unwrap());
        assert!(
            Kind::F32
                .compare(&0f32.to_le_bytes(), &(-0f32).to_le_bytes(), "changed")
                .unwrap()
        );
    }
}
