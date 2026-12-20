//! A package-local grammar callback receives only its declared substitutions.
//! The SDK borrows the input strings until the callback returns. The caller
//! receives either the complete UTF-8 string or an instruction to fall back.
use crate::{Gender, MAX_PARAMETERS, WASM_SCRATCH_BYTES};
use core::fmt;

pub const GENERATION: u32 = 1;
pub const FALLBACK: i32 = -2;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Value<'a> {
    Text(&'a str),
    Integer(i64),
    Unsigned(u64),
    Number(f64),
    Boolean(bool),
}

pub struct Request<'a> {
    pub language: &'a str,
    pub speaker: Gender,
    pub listener: Gender,
    args: [(&'a str, Value<'a>); MAX_PARAMETERS],
    count: usize,
}

impl<'a> Request<'a> {
    pub fn get(&self, name: &str) -> Option<Value<'a>> {
        self.args[..self.count]
            .iter()
            .find(|(k, _)| *k == name)
            .map(|(_, value)| *value)
    }

    pub fn text(&self, name: &str) -> Result<&'a str, fmt::Error> {
        match self.get(name) {
            Some(Value::Text(value)) => Ok(value),
            _ => Err(fmt::Error),
        }
    }

    pub fn integer(&self, name: &str) -> Result<i64, fmt::Error> {
        match self.get(name) {
            Some(Value::Integer(value)) => Ok(value),
            Some(Value::Unsigned(value)) => i64::try_from(value).map_err(|_| fmt::Error),
            _ => Err(fmt::Error),
        }
    }
}

// One byte per tag, little-endian numeric payloads, u16-length UTF-8 strings.
const TEXT: u8 = 1;
const INTEGER: u8 = 2;
const UNSIGNED: u8 = 3;
const NUMBER: u8 = 4;
const BOOLEAN: u8 = 5;

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub fn encode(
    language: &str,
    speaker: Gender,
    listener: Gender,
    args: &[(&str, Value<'_>)],
) -> Option<Vec<u8>> {
    fn string(bytes: &mut Vec<u8>, s: &str) -> Option<()> {
        if s.len() > WASM_SCRATCH_BYTES.saturating_sub(bytes.len() + 2) || s.contains('\0') {
            return None;
        }
        bytes.extend_from_slice(&u16::try_from(s.len()).ok()?.to_le_bytes());
        bytes.extend_from_slice(s.as_bytes());
        Some(())
    }
    if language.is_empty() || args.len() > MAX_PARAMETERS {
        return None;
    }
    let mut bytes = vec![speaker as u8, listener as u8, args.len() as u8];
    string(&mut bytes, language)?;
    for &(name, value) in args {
        string(&mut bytes, name)?;
        match value {
            Value::Text(s) => {
                bytes.push(TEXT);
                string(&mut bytes, s)?;
            }
            Value::Integer(n) => {
                bytes.push(INTEGER);
                bytes.extend_from_slice(&n.to_le_bytes());
            }
            Value::Unsigned(n) => {
                bytes.push(UNSIGNED);
                bytes.extend_from_slice(&n.to_le_bytes());
            }
            Value::Number(n) if n.is_finite() => {
                bytes.push(NUMBER);
                bytes.extend_from_slice(&n.to_le_bytes());
            }
            Value::Boolean(b) => bytes.extend_from_slice(&[BOOLEAN, b as u8]),
            _ => return None,
        }
    }
    (bytes.len() <= WASM_SCRATCH_BYTES).then_some(bytes)
}

impl<'a> Request<'a> {
    #[doc(hidden)]
    pub fn decode(mut bytes: &'a [u8]) -> Option<Self> {
        fn string<'a>(bytes: &mut &'a [u8]) -> Option<&'a str> {
            let len = u16::from_le_bytes(bytes.split_off(..2)?.try_into().ok()?) as usize;
            let s = core::str::from_utf8(bytes.split_off(..len)?).ok()?;
            (!s.contains('\0')).then_some(s)
        }
        let gender = |v| match v {
            0 => Some(Gender::Male),
            1 => Some(Gender::Female),
            2 => Some(Gender::Neutral),
            _ => None,
        };
        if bytes.len() > WASM_SCRATCH_BYTES {
            return None;
        }
        let [speaker, listener, count]: [u8; 3] = bytes.split_off(..3)?.try_into().ok()?;
        let mut request = Self {
            speaker: gender(speaker)?,
            listener: gender(listener)?,
            language: string(&mut bytes)?,
            args: [("", Value::Text("")); MAX_PARAMETERS],
            count: 0,
        };
        if count as usize > MAX_PARAMETERS || request.language.is_empty() {
            return None;
        }
        for _ in 0..count {
            let name = string(&mut bytes)?;
            if name.is_empty() || request.get(name).is_some() {
                return None;
            }
            let value = match *bytes.split_off_first()? {
                TEXT => Value::Text(string(&mut bytes)?),
                INTEGER => {
                    Value::Integer(i64::from_le_bytes(bytes.split_off(..8)?.try_into().ok()?))
                }
                UNSIGNED => {
                    Value::Unsigned(u64::from_le_bytes(bytes.split_off(..8)?.try_into().ok()?))
                }
                NUMBER => {
                    let v = f64::from_le_bytes(bytes.split_off(..8)?.try_into().ok()?);
                    Value::Number(v.is_finite().then_some(v)?)
                }
                BOOLEAN => Value::Boolean(match bytes.split_off_first()? {
                    0 => false,
                    1 => true,
                    _ => return None,
                }),
                _ => return None,
            };
            request.args[request.count] = (name, value);
            request.count += 1;
        }
        bytes.is_empty().then_some(request)
    }
}

#[cfg(any(test, target_arch = "wasm32"))]
fn format(
    buffer: &mut [u8],
    length: i32,
    handler: fn(Request<'_>, &mut dyn fmt::Write) -> fmt::Result,
) -> Option<i32> {
    struct Output {
        bytes: [u8; WASM_SCRATCH_BYTES],
        length: usize,
        failed: bool,
    }
    impl fmt::Write for Output {
        fn write_str(&mut self, s: &str) -> fmt::Result {
            if self.failed || s.len() > self.bytes.len() - self.length || s.contains('\0') {
                self.failed = true;
                return Err(fmt::Error);
            }
            let end = self.length + s.len();
            self.bytes[self.length..end].copy_from_slice(s.as_bytes());
            self.length = end;
            Ok(())
        }
    }
    let request = Request::decode(buffer.get(..usize::try_from(length).ok()?)?)?;
    let mut output = Output {
        bytes: [0; WASM_SCRATCH_BYTES],
        length: 0,
        failed: false,
    };
    if handler(request, &mut output).is_err() || output.failed {
        return Some(FALLBACK);
    }
    buffer
        .get_mut(..output.length)?
        .copy_from_slice(&output.bytes[..output.length]);
    Some(output.length as i32)
}

#[cfg(target_arch = "wasm32")]
#[doc(hidden)]
pub fn dispatch(length: i32, handler: fn(Request<'_>, &mut dyn fmt::Write) -> fmt::Result) -> i32 {
    crate::services::wasm::enter(|buffer| format(buffer, length, handler))
}

/// Register a package-local formatter by its catalog ID.
#[macro_export]
macro_rules! wasm_formatter {
    ($id:literal, $handler:path) => {
        const _: () = {
            #[unsafe(export_name = concat!("gatekit:", $id, "@1"))]
            pub extern "C" fn dispatch(length: i32) -> i32 {
                $crate::formatter::dispatch(length, $handler)
            }
        };
    };
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn scalars_survive_exactly_and_malformed_requests_never_reach_a_callback() {
        let args = [
            ("name", Value::Text("Тав")),
            ("a", Value::Integer((1 << 53) + 1)),
            ("b", Value::Integer(i64::MIN)),
            ("c", Value::Unsigned(u64::MAX)),
            ("x", Value::Number(0.25)),
            ("d", Value::Boolean(true)),
        ];
        let encode =
            |args: &[(&str, Value<'_>)]| super::encode("ru", Gender::Female, Gender::Neutral, args);
        let mut bytes = encode(&args).unwrap();
        let request = Request::decode(&bytes).unwrap();
        assert_eq!(request.language, "ru");
        assert_eq!(
            (request.speaker, request.listener),
            (Gender::Female, Gender::Neutral)
        );
        for (key, value) in args {
            assert_eq!(request.get(key), Some(value));
        }
        assert!(request.integer("c").is_err());
        for len in 0..bytes.len() {
            assert!(Request::decode(&bytes[..len]).is_none());
        }
        *bytes.last_mut().unwrap() = 2;
        assert!(Request::decode(&bytes).is_none());
        assert!(Request::decode(&encode(&[args[0], args[0]]).unwrap()).is_none());
        assert!(encode(&[("a", Value::Number(f64::NAN))]).is_none());
        assert!(encode(&[("b", Value::Text(&"x".repeat(WASM_SCRATCH_BYTES)))]).is_none());
    }

    #[test]
    fn empty_text_is_distinct_from_declined_and_overflowed_output() {
        let mut bytes = encode("en", Gender::Male, Gender::Male, &[]).unwrap();
        let n = bytes.len() as i32;
        bytes.resize(WASM_SCRATCH_BYTES, 0);
        assert_eq!(format(&mut bytes, n, |_, _| Ok(())), Some(0));
        assert_eq!(
            format(&mut bytes, n, |_, w| {
                w.write_str("partial")?;
                Err(fmt::Error)
            }),
            Some(FALLBACK)
        );
        assert_eq!(
            format(&mut bytes, n, |_, w| {
                let _ = w.write_str(&"x".repeat(WASM_SCRATCH_BYTES + 1));
                Ok(())
            }),
            Some(FALLBACK)
        );
        assert_eq!(
            format(&mut bytes, n, |_, w| w.write_str("\0")),
            Some(FALLBACK)
        );
        assert_eq!(
            format(&mut bytes, n, |_, w| w
                .write_str(&"á".repeat(WASM_SCRATCH_BYTES / 2))),
            Some(WASM_SCRATCH_BYTES as i32)
        );
    }
}
