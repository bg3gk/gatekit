use serde_json::Value;
use std::collections::BTreeSet;

pub(crate) const MAX_TEXT: usize = 65536;

/// Encode substitutions for the inner markup language. XML resource writers
/// separately escape the complete message for the surrounding document.
pub(crate) fn escape(text: &str) -> Option<String> {
    let mut output = String::with_capacity(text.len().min(MAX_TEXT));
    crate::xml::escaped(text, true, |piece| {
        if output.len() + piece.len() > MAX_TEXT {
            return Err("Markup substitution exceeds the output limit".into());
        }
        output.push_str(piece);
        Ok(())
    })
    .ok()?;
    Some(output)
}

pub(crate) fn name(s: &str) -> bool {
    let mut bytes = s.bytes();
    matches!(bytes.next(), Some(b'a'..=b'z' | b'A'..=b'Z' | b'_'))
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

#[derive(Clone, Debug)]
enum Part {
    Text(String),
    Field(String),
}

#[derive(Clone, Debug)]
pub(crate) struct Template {
    pub literal: String,
    parts: Vec<Part>,
    pub names: BTreeSet<String>,
}

impl Template {
    pub fn parse(literal: String) -> Result<Self, String> {
        if literal.len() > MAX_TEXT || literal.contains('\0') {
            return Err("Invalid or oversized message".into());
        }
        let mut names = BTreeSet::new();
        let mut parts = Vec::new();
        if literal.contains(['{', '}']) {
            let mut tail = literal.as_str();
            let mut text = String::new();
            while let Some(i) = tail.find(['{', '}']) {
                text.push_str(&tail[..i]);
                tail = &tail[i..];
                if tail.starts_with("{{") || tail.starts_with("}}") {
                    text.push_str(&tail[..1]);
                    tail = &tail[2..];
                    continue;
                }
                let Some((field, end)) = tail.strip_prefix('{').and_then(|s| s.split_once('}'))
                else {
                    return Err("Unmatched brace in message".into());
                };
                if !name(field) {
                    return Err(format!("Invalid parameter {field:?}"));
                }
                if !text.is_empty() {
                    parts.push(Part::Text(std::mem::take(&mut text)))
                }
                names.insert(field.to_owned());
                parts.push(Part::Field(field.to_owned()));
                tail = end;
            }
            text.push_str(tail);
            if !text.is_empty() {
                parts.push(Part::Text(text))
            }
        }
        Ok(Self {
            literal,
            parts,
            names,
        })
    }

    fn expand(&self, mut value: impl FnMut(&str) -> Option<String>) -> Option<String> {
        if self.parts.is_empty() {
            return Some(self.literal.clone());
        }
        let mut text = String::with_capacity(self.literal.len());
        for part in &self.parts {
            match part {
                Part::Text(t) => text.push_str(t),
                Part::Field(field) => text.push_str(&value(field)?),
            }
            if text.len() > MAX_TEXT {
                return None;
            }
        }
        Some(text)
    }

    pub fn format(&self, args: &Value, markup: bool) -> Option<String> {
        self.expand(|field| match args.get(field)? {
            Value::String(s) if markup => escape(s),
            Value::String(s) => Some(s.clone()),
            v if v.is_number() || v.is_boolean() => Some(v.to_string()),
            _ => None,
        })
    }

    pub fn export(&self, params: &[String]) -> Option<String> {
        self.expand(|field| {
            params
                .iter()
                .position(|p| p == field)
                .map(|i| format!("[{}]", i + 1))
        })
    }
}
