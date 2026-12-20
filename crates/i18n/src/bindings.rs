//! SDK accessors are derived solely from the owner's English declarations.
use crate::{ParameterType, Source};
use std::{collections::BTreeMap, fmt::Write};

// Many tiny aliases can refer to one long parameter list.
const MAX_DECLARATIONS: usize = 16 << 20;

// Prefixes keep Rust keywords and leading digits legal. Never splice a path
// segment into Rust syntax without converting it to an ASCII identifier.
fn identifier(text: &str) -> String {
    let mut value = String::new();
    let mut lower = false;
    for ch in text.chars() {
        match ch {
            '.' | '-' | '_' => value.push('_'),
            'A'..='Z' if lower => {
                value.push('_');
                value.push(ch.to_ascii_lowercase());
            }
            ch if ch.is_ascii_alphanumeric() => value.push(ch.to_ascii_lowercase()),
            _ => write!(value, "_u{:x}_", ch as u32).unwrap(),
        }
        lower = ch.is_ascii_lowercase() || ch.is_ascii_digit();
    }
    let normalized = value
        .split('_')
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join("_");
    if normalized.is_empty() {
        "unnamed".into()
    } else {
        normalized
    }
}

fn unique<'a>(names: &mut BTreeMap<String, &'a str>, name: &'a str) -> Result<String, String> {
    let id = identifier(name);
    if let Some(previous) = names.insert(id.clone(), name) {
        return Err(format!(
            "Rust identifier collision between {previous:?} and {name:?}"
        ));
    }
    Ok(id)
}

impl Source {
    /// Generate a native SDK extension trait. The generated code depends only
    /// on gatekit-sdk and contains no translated text or executable package input.
    pub fn rust_bindings(&self, owner: &str) -> Result<String, String> {
        if !gatekit_sdk::valid_package_id(owner) {
            return Err("Expected publisher/package".into());
        }
        self.validate_translation(self)?;
        let mut names = BTreeMap::new();
        let mut declarations = String::new();
        let mut methods = String::new();
        let mut numbers = false;
        for key in self.keys().filter(|key| !key.starts_with("overrides.")) {
            let method = unique(&mut names, key)?;
            let constant = format!("KEY_{}", method.to_ascii_uppercase());
            let path = format!("{owner}/{key}");
            writeln!(declarations, "pub const {constant}: &str = {path:?};").unwrap();
            let types = self.parameter_types(key).unwrap();
            let lifetime = if types.values().any(|kind| *kind == ParameterType::Scalar) {
                "<'a>"
            } else {
                ""
            };
            let mut variables = BTreeMap::new();
            let mut args = String::new();
            write!(methods, "\n    fn text_{method}{lifetime}(&self").unwrap();
            for (name, kind) in types {
                let var = format!(
                    "arg_{}",
                    unique(&mut variables, name).map_err(|error| format!("{key}: {error}"))?
                );
                let ty = match kind {
                    ParameterType::Scalar => "impl Into<gatekit_sdk::Value<'a>>",
                    ParameterType::Text => "&str",
                    ParameterType::Boolean => "bool",
                    ParameterType::Integer => "i64",
                    ParameterType::Number => {
                        numbers = true;
                        "impl Into<Number>"
                    }
                };
                write!(methods, ", {var}: {ty}").unwrap();
                let field = if *kind == ParameterType::Number {
                    ".0"
                } else {
                    ""
                };
                writeln!(args, "            ({name:?}, {var}.into(){field}),").unwrap();
            }
            methods.push_str(") -> Option<String> {\n");
            write!(methods, "        self.format_message({constant}, &[").unwrap();
            if !args.is_empty() {
                write!(methods, "\n{args}        ").unwrap();
            }
            methods.push_str("])\n    }\n");
            if methods.len() + declarations.len() > MAX_DECLARATIONS {
                return Err("Generated declarations exceed 16 MiB".into());
            }
        }
        if names.is_empty() {
            return Err("An English master must define at least one owned key".into());
        }
        if numbers {
            // Preserve integer precision when the same selector also accepts decimals.
            declarations.push_str("\npub struct Number(gatekit_sdk::Value<'static>);\n");
            for ty in ["i32", "u32", "i64", "f64"] {
                writeln!(declarations, "impl From<{ty}> for Number {{\n    fn from(n: {ty}) -> Self {{ Self(n.into()) }}\n}}").unwrap();
            }
        }
        Ok(format!(
            r#"{declarations}
pub trait Messages {{
    fn format_message(&self, key: &str, args: &[(&str, gatekit_sdk::Value<'_>)]) -> Option<String>;
{methods}}}

impl Messages for gatekit_sdk::Client {{
    fn format_message(&self, key: &str, args: &[(&str, gatekit_sdk::Value<'_>)]) -> Option<String> {{
        self.format(key, args)
    }}
}}

impl Messages for (gatekit_sdk::Client, gatekit_sdk::Gender, gatekit_sdk::Gender) {{
    fn format_message(&self, key: &str, args: &[(&str, gatekit_sdk::Value<'_>)]) -> Option<String> {{
        self.0.format_variant(key, args, self.1, self.2)
    }}
}}
"#
        ))
    }
}
