use super::{Error, SUMMARY_VALUE, fmt};
use crate::extensions::Schema;
use std::fmt::Write;

/// Maximum number of mod sections in a summary.
pub const SUMMARY_SECTIONS: usize = 4;
/// Maximum number of fields in a section's response.
pub const SUMMARY_FIELDS: usize = 4;
/// Maximum encoded declaration length in bytes.
pub const SUMMARY_SCHEMA: usize = 512;
pub(super) const ROW_BYTES: usize = 2 + SUMMARY_SCHEMA + 3 * 8 + 1 + SUMMARY_VALUE;
pub(super) const MAX_BYTES: usize = 2 + SUMMARY_SECTIONS * ROW_BYTES;

/// A snapshot from one registration. Compare revisions only within a world
/// and token. A zero revision indicates that no matching sample was read.
#[derive(Debug, PartialEq)]
pub struct SummarySection {
    pub schema: Schema,
    pub token: u64,
    pub revision: u64,
    /// Microseconds since the provider committed this sample to Host.
    pub age_micros: u64,
    /// Packed response in schema order. Use [Self::fields] for unknown types.
    pub value: Result<Vec<u8>, Error>,
}

fn decimal(scalar: &str, bytes: &mut &[u8], output: &mut String) -> Result<(), Error> {
    macro_rules! take {
        ($ty:ty) => {
            <$ty>::from_le_bytes(
                bytes
                    .split_off(..size_of::<$ty>())
                    .ok_or(Error::Internal)?
                    .try_into()
                    .map_err(|_| Error::Internal)?,
            )
        };
    }
    match scalar {
        "u8" => write!(output, "{}", take!(u8)),
        "i32" => write!(output, "{}", take!(i32)),
        "u32" => write!(output, "{}", take!(u32)),
        "i64" => write!(output, "{}", take!(i64)),
        "u64" => write!(output, "{}", take!(u64)),
        _ => return Err(Error::Internal),
    }
    .map_err(|_| Error::Internal)
}

impl SummarySection {
    /// Shared admission limits for Host registration and both wire directions.
    #[doc(hidden)]
    pub fn fits(schema: &Schema, encoded_len: usize) -> bool {
        schema.is_summary()
            && encoded_len <= SUMMARY_SCHEMA
            && schema.response.len() <= SUMMARY_FIELDS
            && schema.response_size() <= SUMMARY_VALUE
    }

    /// Read one exact decimal value without formatting the entire publication.
    /// Both indices are zero-based. Use index zero for a scalar.
    pub fn element(&self, field: usize, index: usize) -> Result<String, Error> {
        let mut bytes = self.value.as_deref().map_err(|e| *e)?;
        let selected = self.schema.response.get(field).ok_or(Error::Invalid)?;
        if index >= selected.count {
            return Err(Error::Invalid);
        }
        let mut value = String::new();
        for (i, f) in self.schema.response.iter().enumerate() {
            let size = f.size();
            if size == 0 {
                return Err(Error::Internal);
            }
            let part = bytes.split_off(..size).ok_or(Error::Internal)?;
            if i == field {
                let start = index * (size / f.count);
                decimal(&f.scalar, &mut &part[start..], &mut value)?;
            }
        }
        if !bytes.is_empty() {
            return Err(Error::Internal);
        }
        Ok(value)
    }

    /// Field names and exact decimal elements in declaration order.
    /// In a guest, prefer [Self::element] for large arrays.
    /// Use `schema.response` to distinguish a scalar from a one-element array.
    pub fn fields(&self) -> Result<Vec<(String, Vec<String>)>, Error> {
        let mut bytes = self.value.as_deref().map_err(|e| *e)?;
        let mut out = Vec::new();
        for f in &self.schema.response {
            let mut values = Vec::new();
            for _ in 0..f.count {
                let mut value = String::new();
                decimal(&f.scalar, &mut bytes, &mut value)?;
                values.push(value);
            }
            out.push((f.name.clone(), values));
        }
        if !bytes.is_empty() {
            return Err(Error::Internal);
        }
        Ok(out)
    }

    // Stay within one guest turn. Format only visible elements and avoid
    // allocating a string for every field name and array element.
    fn preview(&self) -> Result<String, Error> {
        let mut bytes = self.value.as_deref().map_err(|e| *e)?;
        if bytes.len() != self.schema.response_size() {
            return Err(Error::Internal);
        }
        let mut text = String::with_capacity(104);
        for (i, field) in self.schema.response.iter().enumerate() {
            if i == 3 || text.len() + field.name.len() + 2 > 100 {
                text.push_str(" …");
                break;
            }
            let start = text.len();
            text.push(' ');
            text.push_str(&field.name);
            text.push('=');
            let mut part = bytes.split_off(..field.size()).ok_or(Error::Internal)?;
            for j in 0..field.count.min(3) {
                if j != 0 {
                    text.push(',');
                }
                decimal(&field.scalar, &mut part, &mut text)?;
            }
            if field.count > 3 {
                text.push('…');
            }
            if text.len() > 100 {
                text.truncate(start);
                text.push_str(" …");
                break;
            }
        }
        Ok(text)
    }

    fn append(&self, bytes: &mut Vec<u8>) -> Option<()> {
        let schema = self.schema.encode()?;
        if !Self::fits(&self.schema, schema.len()) || self.token == 0 {
            return None;
        }
        let len = bytes.len();
        bytes.extend([0, 0]);
        bytes.extend(schema);
        for n in [self.token, self.revision, self.age_micros] {
            bytes.extend(n.to_le_bytes())
        }
        match &self.value {
            Ok(v) if v.len() == self.schema.response_size() && self.revision != 0 => {
                bytes.push(0);
                bytes.extend(v);
            }
            Ok(_) => bytes.push(Error::Internal as u8),
            Err(e) => bytes.push(*e as u8),
        }
        let size = (bytes.len() - len - 2) as u16;
        bytes[len..len + 2].copy_from_slice(&size.to_le_bytes());
        Some(())
    }

    fn parse(mut bytes: &[u8], selected: bool) -> Option<Self> {
        let len = bytes.len();
        let schema = Schema::decode(&mut bytes)?;
        if !Self::fits(&schema, len - bytes.len()) {
            return None;
        }
        let mut number = || Some(u64::from_le_bytes(bytes.split_off(..8)?.try_into().ok()?));
        let token = number()?;
        let revision = number()?;
        let age_micros = number()?;
        if token == 0 {
            return None;
        }
        let value = match bytes {
            [0, v @ ..] if selected && revision != 0 && v.len() == schema.response_size() => {
                Ok(v.to_vec())
            }
            [code] => Err(Error::from_status(*code).unwrap_or(Error::Internal)),
            _ => Err(Error::Internal),
        };
        Some(Self {
            schema,
            token,
            revision,
            age_micros,
            value,
        })
    }
}

impl fmt::Display for SummarySection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Reserve room for values even with a long, multibyte operation
        // name. Keep all rows within a guest's compact text budget.
        let op = &self.schema.operation;
        let end = op.floor_char_boundary(72);
        f.write_str(&op[..end])?;
        if end < op.len() {
            f.write_str("…")?;
        }
        match self.preview() {
            Err(e) => write!(f, " {e}"),
            Ok(text) => f.write_str(&text),
        }
    }
}

// Leave the built-in reply unchanged when no section is registered.
pub(super) fn append_sections(
    bytes: &mut Vec<u8>,
    rows: Vec<SummarySection>,
    mut error: Option<Error>,
) {
    if rows.is_empty() && error.is_none() {
        return;
    }
    let pos = bytes.len();
    bytes.extend([0, 0]);
    if rows.len() > SUMMARY_SECTIONS {
        error = Some(Error::Capacity)
    }
    for row in rows.iter().take(SUMMARY_SECTIONS) {
        if row.append(bytes).is_some() {
            bytes[pos] += 1
        } else {
            error = Some(Error::Internal)
        }
    }
    bytes[pos + 1] = error.map_or(0, |e| e as u8);
}

pub(super) fn parse_sections(
    mut bytes: &[u8],
    selected: bool,
) -> Option<(Vec<SummarySection>, Option<Error>)> {
    if bytes.is_empty() {
        return Some((vec![], None));
    }
    if bytes.len() > MAX_BYTES {
        return None;
    }
    let count = *bytes.split_off_first()? as usize;
    let mut error = match *bytes.split_off_first()? {
        0 if count != 0 => None,
        code => Some(Error::from_status(code)?),
    };
    if count > SUMMARY_SECTIONS {
        return None;
    }
    let mut rows = Vec::<SummarySection>::with_capacity(count);
    for _ in 0..count {
        let size = u16::from_le_bytes(bytes.split_off(..2)?.try_into().ok()?) as usize;
        match SummarySection::parse(bytes.split_off(..size)?, selected) {
            Some(row)
                if rows.iter().all(|r| {
                    r.schema.operation != row.schema.operation
                        || r.schema.generation != row.schema.generation
                }) =>
            {
                rows.push(row)
            }
            _ => error = Some(Error::Internal),
        }
    }
    bytes.is_empty().then_some((rows, error))
}
