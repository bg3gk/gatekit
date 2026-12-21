//! Deterministic CBOR shared by package indexes, operations and storage.
use crate::invalid;
use ciborium::Value;
use ciborium_ll::{Decoder, Encoder, Header};
use serde::{Serialize, de::DeserializeOwned};
use std::io;

const MAX_DEPTH: usize = 64;

/// Count definite-length data without building an intermediate Value. Key
/// ordering does not affect the size of Prepare keys or JSON values.
pub(crate) fn charge<T: Serialize + ?Sized>(input: &T, remaining: &mut usize) -> io::Result<()> {
    struct Limit<'a>(&'a mut usize);
    impl io::Write for Limit<'_> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            *self.0 = self
                .0
                .checked_sub(bytes.len())
                .ok_or(io::ErrorKind::FileTooLarge)?;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    ciborium::into_writer(input, Limit(remaining)).map_err(io::Error::other)
}

pub fn encode<T: Serialize + ?Sized>(input: &T) -> io::Result<Vec<u8>> {
    let mut value = Value::serialized(input).map_err(io::Error::other)?;
    order(&mut value, 0)?;
    let mut result = Vec::new();
    ciborium::into_writer(&value, &mut result).map_err(io::Error::other)?;
    Ok(result)
}

fn order(value: &mut Value, depth: usize) -> io::Result<()> {
    if depth > MAX_DEPTH {
        return Err(invalid("CBOR nesting limit exceeded"));
    }
    match value {
        Value::Array(items) => {
            for item in items {
                order(item, depth + 1)?;
            }
        }
        Value::Map(entries) => {
            for (key, value) in entries.iter_mut() {
                if !key.is_text() {
                    return Err(invalid("CBOR map key must be text"));
                }
                order(value, depth + 1)?;
            }
            // For definite text, encoded length increases strictly with UTF-8 length.
            entries.sort_unstable_by(|(a, _), (b, _)| {
                let a = a.as_text().unwrap();
                let b = b.as_text().unwrap();
                (a.len(), a).cmp(&(b.len(), b))
            });
            if entries.windows(2).any(|pair| pair[0].0 == pair[1].0) {
                return Err(invalid("Repeated CBOR map key"));
            }
        }
        Value::Float(n) if !n.is_finite() => return Err(invalid("Non-finite CBOR float")),
        Value::Tag(..) => return Err(invalid("Unexpected CBOR tag")),
        _ => {}
    }
    Ok(())
}

pub fn decode<T: DeserializeOwned>(input: &[u8]) -> io::Result<T> {
    // Check lengths and every map (even ignored fields) before Serde allocates.
    let mut remaining = input;
    item(&mut remaining, 0)?;
    if !remaining.is_empty() {
        return Err(invalid("Trailing CBOR data"));
    }
    ciborium::from_reader(input).map_err(|e| invalid(e.to_string()))
}

/// Locate the one-byte null placeholder in a map produced by encode().
/// Skip complete keys and values so user data can never act as a marker.
pub(crate) fn placeholder(encoded: &[u8], field: &str) -> io::Result<usize> {
    let mut input = encoded;
    let Header::Map(Some(count)) = header(&mut input)? else {
        return Err(invalid("Expected a CBOR map"));
    };
    for _ in 0..count {
        let Header::Text(Some(size)) = header(&mut input)? else {
            return Err(invalid("Expected a text map key"));
        };
        if text(&mut input, size)? == field {
            let position = encoded.len() - input.len();
            if header(&mut input)? == Header::Simple(22) {
                return Ok(position);
            }
            break;
        }
        item(&mut input, 1)?;
    }
    Err(invalid("Missing CBOR placeholder"))
}

fn header(input: &mut &[u8]) -> io::Result<Header> {
    let mut decoder = Decoder::from(*input);
    let head = decoder.pull().map_err(|_| invalid("Invalid CBOR header"))?;
    let mut buf = [0u8; 9];
    let mut output = io::Cursor::new(&mut buf[..]);
    Encoder::from(&mut output).push(head)?;
    let size = output.position() as usize;
    if size != decoder.offset() || input[..size] != buf[..size] {
        return Err(invalid("Non-canonical CBOR header"));
    }
    *input = &input[size..];
    Ok(head)
}

fn take<'a>(input: &mut &'a [u8], len: usize) -> io::Result<&'a [u8]> {
    input
        .split_off(..len)
        .ok_or_else(|| invalid("Truncated CBOR"))
}

fn text<'a>(input: &mut &'a [u8], len: usize) -> io::Result<&'a str> {
    std::str::from_utf8(take(input, len)?).map_err(|_| invalid("Invalid CBOR text"))
}

fn item(input: &mut &[u8], depth: usize) -> io::Result<()> {
    if depth > MAX_DEPTH {
        return Err(invalid("CBOR nesting limit exceeded"));
    }
    match header(input)? {
        Header::Positive(_) | Header::Negative(_) | Header::Simple(20..=22) => {}
        Header::Float(n) if n.is_finite() => {}
        Header::Bytes(Some(len)) => {
            take(input, len)?;
        }
        Header::Text(Some(len)) => {
            text(input, len)?;
        }
        Header::Array(Some(count)) => {
            for _ in 0..count {
                item(input, depth + 1)?;
            }
        }
        Header::Map(Some(count)) => {
            let mut last = None;
            for _ in 0..count {
                let Header::Text(Some(len)) = header(input)? else {
                    return Err(invalid("Expected definite CBOR text key"));
                };
                let key = (len, text(input, len)?);
                if last.is_some_and(|previous| previous >= key) {
                    return Err(invalid("Repeated or unordered CBOR key"));
                }
                last = Some(key);
                item(input, depth + 1)?;
            }
        }
        _ => return Err(invalid("Unsupported CBOR representation")),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counting_stops_at_the_first_overflowing_value() {
        let data = serde_json::json!({"aa": 24, "z": [1.5, 0.95, false, "", 0, "ж"]});
        let mut exact = encode(&data).unwrap().len();
        assert!(charge(&data, &mut (exact - 1)).is_err());
        charge(&data, &mut exact).unwrap();
        assert_eq!(exact, 0);

        struct EarlyStop;
        impl Serialize for EarlyStop {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                use serde::ser::SerializeSeq;
                let mut seq = serializer.serialize_seq(Some(2))?;
                seq.serialize_element("more than one byte")?;
                panic!("visited a second element after exhausting the budget")
            }
        }
        assert!(charge(&EarlyStop, &mut 2).is_err());
    }

    #[test]
    fn shortest_numbers_and_length_first_order() {
        let data = serde_json::json!({"aa": 24, "z": [1.5, false, "", 0]});
        let encoded = encode(&data).unwrap();
        assert_eq!(
            encoded,
            b"\xa2\x61z\x84\xf9\x3e\x00\xf4\x60\x00\x62aa\x18\x18"
        );
        assert_eq!(decode::<serde_json::Value>(&encoded).unwrap(), data);
        assert_eq!(decode::<f64>(&encode(&0.95).unwrap()).unwrap(), 0.95);
    }

    #[test]
    fn rejects_invalid_and_noncanonical_inputs() {
        for bytes in [
            &[0x18, 0][..],
            &[0x9f, 0xff],
            &[0, 1],
            &[0xa1, 1, 2],
            &[0xfa, 0x3f, 0x80, 0, 0],
            &[0x61, 0xff],
            &[0x42, 0],
            b"\xa2\x61a\x00\x61a\x01",
            b"\xa2\x61b\x00\x61a\x00",
            &[0x81; MAX_DEPTH + 2],
            &[0x9b, 255, 255, 255, 255, 255, 255, 255, 255],
        ] {
            assert!(decode::<Value>(bytes).is_err(), "{bytes:?}");
        }
    }
}
