use crate::{
    Gender, Variant, canonical,
    template::{Template, name},
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::Arc,
};

mod json;
use json::Node;

pub const SOURCE_LIMIT: usize = 1024 * 1024;

/// Manifest fallbacks and all translated cards share the same display limits.
pub fn validate_card(title: &str, description: &str) -> Result<(), String> {
    card_text("mod.title", title)?;
    card_text("mod.description", description)
}

fn card_text(key: &str, value: &str) -> Result<(), String> {
    let description = key == "mod.description";
    let limit = if description { 16 << 10 } else { 256 };
    if value.trim().is_empty()
        || value.len() > limit
        || value
            .chars()
            .any(|c| c.is_control() && !(description && matches!(c, '\n' | '\r' | '\t')))
    {
        return Err(format!("Invalid or oversized card field: {key}"));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParameterType {
    Scalar,
    Text,
    Integer,
    Number,
    Boolean,
}

impl ParameterType {
    pub(crate) fn accepts(self, arg: &Value) -> bool {
        match self {
            Self::Scalar => arg.is_string() || arg.is_number() || arg.is_boolean(),
            Self::Text => arg.is_string(),
            Self::Integer => arg.is_i64() || arg.is_u64(),
            Self::Number => arg.is_number(),
            Self::Boolean => arg.is_boolean(),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Body {
    Text(Template),
    Plural {
        selector: String,
        forms: BTreeMap<String, Template>,
    },
    Formatter(String),
}

#[derive(Clone, Debug)]
pub(crate) struct Message {
    pub body: Body,
    pub names: BTreeSet<String>,
    pub types: BTreeMap<String, ParameterType>,
}

impl Message {
    pub(crate) fn check_against(
        &self,
        owner: &Message,
        exported: bool,
    ) -> Result<(), &'static str> {
        // A translation may accept a wider input type, but every valid call
        // to the owner's contract must still be valid after translation.
        if self.types.len() != owner.types.len()
            || !owner.types.iter().all(|(key, expected)| {
                self.types.get(key).is_some_and(|actual| {
                    *actual == ParameterType::Scalar
                        || expected == actual
                        || (*expected == ParameterType::Integer && *actual == ParameterType::Number)
                })
            })
        {
            return Err("parameter mismatch");
        }
        if exported && self.literal().is_none() {
            return Err("dynamic translation cannot be exported");
        }
        Ok(())
    }

    pub fn literal(&self) -> Option<&str> {
        match &self.body {
            Body::Text(t) => Some(&t.literal),
            _ => None,
        }
    }

    fn parse(node: Node) -> Result<Self, String> {
        let mut types = BTreeMap::new();
        let (body, names) = match node {
            Node::Text(value) => {
                let template = Template::parse(value)?;
                let names = template.names.clone();
                (Body::Text(template), names)
            }
            Node::Object(mut data) if data.contains_key("$plural") => {
                let selector = data.remove("$plural").unwrap().text()?;
                if !name(&selector) || !data.contains_key("other") {
                    return Err("Expected a named plural selector and an other form".into());
                }
                types.insert(selector.clone(), ParameterType::Number);
                let mut names = BTreeSet::from([selector.clone()]);
                let mut forms = BTreeMap::new();
                for (key, value) in data {
                    if !matches!(
                        key.as_str(),
                        "zero" | "one" | "two" | "few" | "many" | "other"
                    ) {
                        return Err(format!("Unknown plural form {key}"));
                    }
                    let template = Template::parse(value.text()?)?;
                    names.extend(template.names.iter().cloned());
                    forms.insert(key, template);
                }
                (Body::Plural { selector, forms }, names)
            }
            Node::Object(mut data) => {
                let params = data.remove("params").ok_or("Missing params")?.object()?;
                for (key, ty) in params {
                    if !name(&key) {
                        return Err(format!("Invalid parameter {key}"));
                    }
                    let kind = match ty.text()?.as_str() {
                        "text" => ParameterType::Text,
                        "integer" => ParameterType::Integer,
                        "number" => ParameterType::Number,
                        "boolean" => ParameterType::Boolean,
                        _ => return Err(format!("Invalid type for {key}")),
                    };
                    types.insert(key, kind);
                }
                let names = types.keys().cloned().collect();
                let body = if let Some(id) = data.remove("$formatter") {
                    let id = id.text()?;
                    if id.len() > 256 || !id.split('.').all(name) {
                        return Err("Invalid formatter name".into());
                    }
                    Body::Formatter(id)
                } else {
                    let text = data.remove("$text").ok_or("Unknown message form")?.text()?;
                    let template = Template::parse(text)?;
                    if template.names != names {
                        return Err("Template fields differ from params".into());
                    }
                    Body::Text(template)
                };
                if !data.is_empty() {
                    return Err("Unknown message attributes".into());
                }
                (body, names)
            }
            _ => return Err("Expected a message string or object".into()),
        };
        if names.len() > gatekit_sdk::MAX_PARAMETERS {
            return Err(format!(
                "More than {} named parameters",
                gatekit_sdk::MAX_PARAMETERS
            ));
        }
        for key in &names {
            types.entry(key.clone()).or_insert(ParameterType::Scalar);
        }
        Ok(Self { body, names, types })
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Declaration {
    pub handle: Option<String>,
    pub version: u16,
    pub params: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Source {
    pub(crate) messages: BTreeMap<Variant, BTreeMap<String, Arc<Message>>>,
    pub(crate) exports: BTreeMap<String, Declaration>,
}

impl Source {
    pub fn language(path: &Path) -> Result<Option<String>, String> {
        if !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        {
            return Ok(None);
        }
        canonical(
            path.file_stem()
                .and_then(|s| s.to_str())
                .ok_or("Invalid locale filename")?,
        )
        .map(Some)
    }

    /// Parse one UTF-8 catalog without loading the package or resolving formatters.
    pub fn parse(src: &str) -> Result<Self, String> {
        if src.len() > SOURCE_LIMIT {
            return Err("Catalog exceeds 1 MiB".into());
        }
        let src = src.strip_prefix('\u{feff}').unwrap_or(src);
        crate::cache::source(src, || Self::parse_inner(src))
    }

    /// Apply the file's language rules even if it is outside the active fallback chain.
    pub fn parse_for_language(tag: &str, src: &str) -> Result<Self, String> {
        let language = canonical(tag)?;
        let source = Self::parse(src)?;
        if language != "en" && !source.exports.is_empty() {
            return Err("Declare exports only in en.json".into());
        }
        Ok(source)
    }

    fn parse_inner(src: &str) -> Result<Self, String> {
        let mut root = serde_json::from_str::<Node>(src)
            .map_err(|e| e.to_string())?
            .object()?;
        let mut source = Source::default();
        let mut references = BTreeMap::new();
        if let Some(variants) = root.remove("variants") {
            let mut pairs = BTreeSet::new();
            for (key, value) in variants.object()? {
                let (speaker, listener) = key.split_once('.').unwrap_or((&key, "male"));
                let gender = |s: &str| match s {
                    "male" => Ok(Gender::Male),
                    "female" => Ok(Gender::Female),
                    "neutral" => Ok(Gender::Neutral),
                    _ => Err(format!("Invalid grammatical gender {s}")),
                };
                let variant = Variant {
                    speaker: gender(speaker)?,
                    listener: gender(listener)?,
                };
                if variant == Variant::default() || !pairs.insert(variant) {
                    return Err(format!("Repeated grammatical variant {key}"));
                }
                source.table(value.object()?, "", variant, 0, &mut references)?;
            }
        }
        let exports = root.remove("exports");
        source.table(root, "", Variant::default(), 0, &mut references)?;
        source.resolve(&references)?;
        if let Some(exports) = exports {
            for (path, value) in exports.object()? {
                let spec = Declaration::parse(value).map_err(|e| format!("{path}: {e}"))?;
                let message = source
                    .messages
                    .get(&Variant::default())
                    .and_then(|m| m.get(&path));
                if path.starts_with("overrides.") || message.and_then(|m| m.literal()).is_none() {
                    return Err(format!("{path}: exports require an owned static message"));
                }
                if source.parameters(&path) != Some(&spec.params.iter().cloned().collect()) {
                    return Err(format!(
                        "{path}: exported parameter names differ from the template"
                    ));
                }
                source.exports.insert(path, spec);
            }
        }
        Ok(source)
    }

    fn table(
        &mut self,
        table: BTreeMap<String, Node>,
        prefix: &str,
        variant: Variant,
        depth: usize,
        references: &mut BTreeMap<String, String>,
    ) -> Result<(), String> {
        if depth > 32 {
            return Err("Catalog nesting exceeds 32 levels".into());
        }
        for (key, node) in table {
            let handle = prefix == "overrides.bg3";
            if prefix == "overrides" {
                if key != "bg3" && !gatekit_sdk::valid_package_id(&key) {
                    return Err(format!("Invalid override target {key}"));
                }
            } else if handle {
                validate_handle(&key)?;
            } else if key.contains(['.', '/'])
                || key.starts_with('$')
                || prefix.is_empty() && matches!(key.as_str(), "exports" | "variants")
            {
                return Err(format!("Invalid path segment {key}"));
            }
            let path = if prefix.is_empty() {
                key
            } else {
                format!("{prefix}.{key}")
            };
            if path.len() > 512 {
                return Err("Message path exceeds 512 bytes".into());
            }
            if let Node::Object(fields) = &node
                && !handle
                && !fields.keys().any(|k| k.starts_with('$'))
            {
                self.table(node.object()?, &path, variant, depth + 1, references)?;
                continue;
            }
            let local = path
                .strip_prefix("overrides.")
                .map_or(Some(path.as_str()), |s| s.split_once('.').map(|p| p.1))
                .filter(|_| path != "overrides")
                .ok_or("Overrides must be grouped by owner")?;
            let card = !handle && matches!(local, "mod.title" | "mod.description");
            if let Node::Object(fields) = &node
                && let Some(Node::Text(target)) = fields.get("$ref")
            {
                if fields.len() != 1
                    || card
                    || local != path
                    || variant != Variant::default()
                    || target.starts_with("overrides.")
                    || target.len() > 512
                {
                    return Err(format!(
                        "{path}: expected a local default message reference"
                    ));
                }
                references.insert(path, target.clone());
                continue;
            }
            let msg = Message::parse(node).map_err(|e| format!("{path}: {e}"))?;
            if handle && (!msg.names.is_empty() || msg.literal().is_none()) {
                return Err("BG3 overrides use literal text with positional [1] parameters".into());
            }
            if card {
                if !msg.names.is_empty() || msg.literal().is_none() {
                    return Err(format!("{local}: metadata must be a string literal"));
                }
                card_text(local, msg.literal().unwrap())?;
            }
            self.messages
                .entry(variant)
                .or_default()
                .insert(path, Arc::new(msg));
        }
        Ok(())
    }

    /// Follow only local aliases in this file. Sharing the compiled message
    /// prevents repeated references from multiplying its memory footprint.
    fn resolve(&mut self, references: &BTreeMap<String, String>) -> Result<(), String> {
        if references.is_empty() {
            return Ok(());
        }
        let messages = self.messages.entry(Variant::default()).or_default();
        for (key, target) in references {
            let mut seen = BTreeSet::from([key]);
            let mut current = target;
            while let Some(next) = references.get(current) {
                if !seen.insert(current) || seen.len() > 32 {
                    return Err(format!("{key}: recursive or oversized reference chain"));
                }
                current = next;
            }
            let message = messages
                .get(current)
                .filter(|message| message.literal().is_some())
                .ok_or_else(|| format!("{key}: expected a static local template at {current}"))?;
            messages.insert(key.clone(), Arc::clone(message));
        }
        Ok(())
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.messages
            .get(&Variant::default())
            .into_iter()
            .flat_map(|m| m.keys().map(String::as_str))
    }

    /// An unexpanded string. Plural forms and formatters have no single literal.
    pub fn literal(&self, key: &str) -> Option<&str> {
        self.messages.get(&Variant::default())?.get(key)?.literal()
    }

    pub fn parameter_types(&self, key: &str) -> Option<&BTreeMap<String, ParameterType>> {
        Some(&self.messages.get(&Variant::default())?.get(key)?.types)
    }

    pub fn parameters(&self, key: &str) -> Option<&BTreeSet<String>> {
        Some(&self.messages.get(&Variant::default())?.get(key)?.names)
    }

    /// Check the definitions present in this file against the English master.
    /// Omitted keys fall back. Overrides need the ordered catalog of packages
    /// and are checked separately by Catalog::diagnostics.
    pub fn validate_translation(&self, master: &Source) -> Result<(), String> {
        let defaults = master.messages.get(&Variant::default());
        for (variant, messages) in &self.messages {
            for (key, message) in messages {
                if key.starts_with("overrides.") {
                    continue;
                }
                let description = || {
                    if *variant == Variant::default() {
                        key.clone()
                    } else {
                        format!("{key} ({:?}/{:?})", variant.speaker, variant.listener)
                    }
                };
                let owner = defaults
                    .and_then(|group| group.get(key))
                    .ok_or_else(|| format!("Unknown translation target {}", description()))?;
                message
                    .check_against(owner, master.exports.contains_key(key))
                    .map_err(|reason| format!("{reason} for {}", description()))?;
            }
        }
        Ok(())
    }

    pub fn has_overrides(&self) -> bool {
        self.messages
            .values()
            .any(|group| group.keys().any(|key| key.starts_with("overrides.")))
    }

    /// Package-local callbacks required by this language, including overrides
    /// and all grammatical forms. Inspection never instantiates the module.
    pub fn formatters(&self) -> impl Iterator<Item = (&str, &BTreeMap<String, ParameterType>)> {
        self.messages
            .values()
            .flat_map(|group| group.values())
            .filter_map(|message| {
                if let Body::Formatter(id) = &message.body {
                    Some((id.as_str(), &message.types))
                } else {
                    None
                }
            })
    }

    pub fn has_owned_messages(&self) -> bool {
        self.messages
            .values()
            .any(|group| group.keys().any(|key| !key.starts_with("overrides.")))
    }

    pub fn has_exports(&self) -> bool {
        !self.exports.is_empty()
            || self
                .messages
                .values()
                .any(|group| group.keys().any(|key| key.starts_with("overrides.bg3.")))
    }
}

impl Declaration {
    fn parse(node: Node) -> Result<Self, String> {
        let mut spec = Self {
            handle: None,
            version: 1,
            params: Vec::new(),
        };
        for (key, value) in node.object()? {
            match (key.as_str(), value) {
                ("version", Node::Version(version)) => spec.version = version,
                ("handle", Node::Text(handle)) => {
                    validate_handle(&handle)?;
                    spec.handle = Some(handle);
                }
                ("params", Node::Params(params)) => {
                    let mut seen = BTreeSet::new();
                    for arg in &params {
                        if !name(arg) || !seen.insert(arg) {
                            return Err(format!("Invalid or duplicate parameter {arg}"));
                        }
                    }
                    spec.params = params;
                }
                _ => return Err(format!("Invalid export attribute {key}")),
            }
        }
        Ok(spec)
    }
}

fn validate_handle(s: &str) -> Result<(), String> {
    if s.is_empty() || s.len() > 64 || s.contains('\0') {
        return Err("Expected a BG3 handle of 1 to 64 bytes".into());
    }
    Ok(())
}
