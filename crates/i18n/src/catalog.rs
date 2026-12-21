use crate::{
    Entry, Export, FormatRequest, Formatter, Source, Variant, canonical,
    runtime::Rules,
    source::{Body, Declaration, Message, SOURCE_LIMIT},
    stable_handle,
    template::{MAX_TEXT, escape},
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::Path,
    sync::{Arc, Mutex},
};

struct Layer {
    source: Arc<str>,
    order: usize,
    language: usize,
    message: Arc<Message>,
    rules: Option<Arc<Rules>>,
    active: bool,
}

/// Static provenance of one declaration, including shadowed translations.
pub struct Contribution<'a> {
    pub owner: &'a str,
    pub key: &'a str,
    pub source: &'a str,
    pub language: &'a str,
    pub variant: Variant,
    pub literal: Option<&'a str>,
    pub valid: bool,
}

/// The winning definition for the default grammatical form.
#[derive(Debug, PartialEq, Eq)]
pub struct LiteralPreview<'a> {
    pub source: &'a str,
    pub language: &'a str,
    /// Display text, including intentional empty strings. A message requiring
    /// arguments or a package formatter has no static preview.
    pub literal: Option<String>,
}

#[derive(Default)]
struct Record {
    // Only the owner's default English definition can establish this contract.
    contract: Option<Arc<Message>>,
    export: Option<Declaration>,
    forms: BTreeMap<Variant, Vec<Layer>>,
}

impl Record {
    fn valid(&self, message: &Message) -> bool {
        self.contract
            .as_ref()
            .is_some_and(|owner| message.check_against(owner, self.export.is_some()).is_ok())
    }

    fn candidates(&self, variant: Variant, language: usize) -> impl Iterator<Item = &Layer> {
        self.forms
            .get(&variant)
            .into_iter()
            .flatten()
            .rev()
            .filter(move |layer| layer.language == language && self.valid(&layer.message))
    }
}

struct Prepared {
    language: usize,
    source: Source,
    rules: Option<Arc<Rules>>,
    active: bool,
}

enum Failure {
    Missing,
    Arguments,
}

pub struct Catalog {
    languages: Vec<String>,
    records: BTreeMap<String, BTreeMap<String, Record>>,
    order: usize,
    warnings: Mutex<BTreeSet<String>>,
    formatter: Option<Arc<dyn Formatter>>,
}

impl Catalog {
    pub fn new(locale: &str) -> Self {
        let tag = canonical(locale).unwrap_or_else(|_| "en".into());
        let mut languages = vec![tag];
        // Windows may name the region while BG3 catalogs name the script.
        // Keep an exact regional file ahead of the script's translations.
        while let Some(tag) = languages.last() {
            let parent = match tag.as_str() {
                "zh-CN" | "zh-SG" => "zh-Hans",
                "zh-TW" | "zh-HK" | "zh-MO" => "zh-Hant",
                _ => match tag.rsplit_once('-') {
                    Some((parent, _)) => parent,
                    None => break,
                },
            };
            languages.push(parent.to_owned());
        }
        if languages.last().unwrap() != "en" {
            languages.push("en".into())
        }
        Self {
            languages,
            records: BTreeMap::new(),
            order: 0,
            warnings: Mutex::new(BTreeSet::new()),
            formatter: None,
        }
    }

    /// Only active layers may request a formatter. Preview layers remain inert.
    pub fn with_formatter(mut self, formatter: Arc<dyn Formatter>) -> Self {
        self.formatter = Some(formatter);
        self
    }

    pub fn locale(&self) -> &str {
        &self.languages[0]
    }

    pub fn fallbacks(&self) -> impl Iterator<Item = &str> {
        self.languages.iter().map(String::as_str)
    }

    pub fn has_exports(&self) -> bool {
        self.records.contains_key("bg3")
            || self
                .records
                .values()
                .flat_map(|m| m.values())
                .any(|record| record.export.is_some())
    }

    /// Only load guest code for a contributing package in the active chain.
    /// Invalid overrides and metadata-only layers cannot request a formatter.
    pub fn requires_formatter(&self, source: &str) -> bool {
        self.records
            .values()
            .flat_map(|m| m.values())
            .any(|record| {
                record.forms.values().flatten().any(|layer| {
                    layer.active
                        && layer.source.as_ref() == source
                        && matches!(&layer.message.body, Body::Formatter(_))
                        && record.valid(&layer.message)
                })
            })
    }

    pub fn contributions(&self) -> impl Iterator<Item = Contribution<'_>> {
        self.records.iter().flat_map(move |(owner, entries)| {
            entries.iter().flat_map(move |(key, record)| {
                record.forms.iter().flat_map(move |(variant, layers)| {
                    layers.iter().map(move |layer| Contribution {
                        owner,
                        key,
                        source: &layer.source,
                        language: &self.languages[layer.language],
                        variant: *variant,
                        literal: layer.message.literal(),
                        valid: record.valid(&layer.message),
                    })
                })
            })
        })
    }

    /// Resolve the first valid definition without invoking guest code or
    /// recording lookup warnings. A dynamic winner still shadows lower layers.
    pub fn preview_literal(&self, owner: &str, key: &str) -> Option<LiteralPreview<'_>> {
        let record = self.records.get(owner)?.get(key)?;
        let layer = (0..self.languages.len())
            .find_map(|language| record.candidates(Variant::default(), language).next())?;
        let literal = match &layer.message.body {
            Body::Text(template) if template.names.is_empty() => {
                template.format(&Value::Null, false)
            }
            _ => None,
        };
        Some(LiteralPreview {
            source: &layer.source,
            language: &self.languages[layer.language],
            literal,
        })
    }

    pub fn add_preview_dir(&mut self, owner: &str, dir: &Path) -> Result<(), String> {
        self.read_dir(owner, dir, false)
    }

    pub fn add_preview(&mut self, owner: &str, tag: &str, text: &str) -> Result<(), String> {
        if let Some(layer) = self.prepare(tag, text, false)? {
            self.install(owner, layer);
        }
        Ok(())
    }

    pub fn load<'a>(
        locale: &str,
        packages: impl IntoIterator<Item = (&'a str, &'a Path)>,
    ) -> Result<Self, String> {
        let mut catalog = Self::new(locale);
        for (owner, dir) in packages {
            catalog.add_dir(owner, dir)?
        }
        for diagnostic in catalog.diagnostics() {
            catalog.warn(diagnostic)
        }
        Ok(catalog)
    }

    /// Resolve the same layers for inspection or export without invoking a package.
    pub fn inspect<'a>(
        locale: &str,
        packages: impl IntoIterator<Item = (&'a str, &'a Path)>,
    ) -> Result<Self, String> {
        let mut catalog = Self::new(locale);
        for (owner, dir) in packages {
            catalog.read_dir(owner, dir, false)?
        }
        Ok(catalog)
    }

    fn prepare(&self, tag: &str, src: &str, execute: bool) -> Result<Option<Prepared>, String> {
        let source = Source::parse_for_language(tag, src)?;
        let Some(language) = self.languages.iter().position(|t| t == tag) else {
            return Ok(None);
        };
        let plurals = source
            .messages
            .values()
            .flat_map(|m| m.values())
            .any(|m| matches!(m.body, Body::Plural { .. }));
        let rules = plurals.then(|| Rules::new(tag).map(Arc::new)).transpose()?;
        Ok(Some(Prepared {
            language,
            source,
            rules,
            active: execute,
        }))
    }

    fn install(&mut self, owner: &str, prepared: Prepared) {
        let Prepared {
            language,
            source,
            rules,
            active,
        } = prepared;
        let provider: Arc<str> = owner.into();
        self.order += 1;
        for (variant, messages) in source.messages {
            for (path, message) in messages {
                let target = path
                    .strip_prefix("overrides.")
                    .and_then(|path| path.split_once('.'));
                let (id, key) = target.unwrap_or((owner, &path));
                let record = self
                    .records
                    .entry(id.to_owned())
                    .or_default()
                    .entry(key.to_owned())
                    .or_default();
                if id == "bg3"
                    || target.is_none()
                        && variant == Variant::default()
                        && self.languages[language] == "en"
                {
                    record.contract.get_or_insert_with(|| Arc::clone(&message));
                }
                record.forms.entry(variant).or_default().push(Layer {
                    source: provider.clone(),
                    order: self.order,
                    language,
                    message,
                    rules: rules.clone(),
                    active,
                });
            }
        }
        for (path, mut spec) in source.exports {
            spec.handle
                .get_or_insert_with(|| stable_handle(owner, &path));
            self.records
                .entry(owner.to_owned())
                .or_default()
                .entry(path)
                .or_default()
                .export = Some(spec);
        }
    }

    /// Add an overlay. Parse and initialize it before modifying the live index.
    pub fn add(&mut self, owner: &str, lang: &str, source: &str) -> Result<(), String> {
        let tag = canonical(lang)?;
        if let Some(prepared) = self.prepare(&tag, source, true)? {
            self.install(owner, prepared)
        }
        Ok(())
    }

    /// Prepare all fallback languages before publishing any of them.
    pub fn add_dir(&mut self, owner: &str, dir: &Path) -> Result<(), String> {
        self.read_dir(owner, dir, true)
    }

    fn read_dir(&mut self, owner: &str, dir: &Path, execute: bool) -> Result<(), String> {
        let mut pending = Vec::new();
        for (tag, path) in crate::locale_files(dir)? {
            if !self.languages.contains(&tag) {
                continue;
            }
            let prepare = || {
                let mut src = String::new();
                fs::File::open(&path)
                    .and_then(|f| f.take(SOURCE_LIMIT as u64 + 1).read_to_string(&mut src))
                    .map_err(|e| e.to_string())?;
                self.prepare(&tag, &src, execute)
            };
            if let Some(prepared) = prepare().map_err(|e| format!("{}: {e}", path.display()))? {
                pending.push(prepared)
            }
        }
        for source in pending {
            self.install(owner, source)
        }
        Ok(())
    }

    pub fn diagnostics(&self) -> Vec<String> {
        let mut errors = BTreeSet::new();
        for (owner, records) in &self.records {
            for (key, record) in records {
                let Some(contract) = record.contract.as_ref() else {
                    errors.insert(format!("Unknown translation target {owner}/{key}"));
                    continue;
                };
                for layer in record.forms.values().flatten() {
                    if let Err(reason) = layer
                        .message
                        .check_against(contract, record.export.is_some())
                    {
                        errors.insert(format!(
                            "{} {}: {reason} for {owner}/{key}",
                            layer.source, self.languages[layer.language]
                        ));
                    }
                }
            }
        }
        errors.into_iter().collect()
    }

    fn warn(&self, warning: String) {
        if let Ok(mut warnings) = self.warnings.lock()
            && warnings.len() < 128
            && warnings.insert(warning.clone())
        {
            eprintln!("GateKit localization: {warning}")
        }
    }

    pub fn warnings(&self) -> Vec<String> {
        self.warnings
            .lock()
            .map(|set| set.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn text(&self, owner: &str, key: &str) -> String {
        self.format(owner, key, &Value::Null)
    }

    pub fn format(&self, owner: &str, key: &str, args: &Value) -> String {
        self.format_variant(owner, key, args, Variant::default())
    }

    pub fn format_variant(&self, owner: &str, key: &str, args: &Value, variant: Variant) -> String {
        self.checked_format_variant(owner, key, args, variant)
            .unwrap_or_else(|| key.to_owned())
    }

    /// Preserve the SDK's key fallback for a missing translation. Invalid
    /// arguments for a known message instead signal an unavailable operation.
    pub fn checked_format_variant(
        &self,
        owner: &str,
        key: &str,
        args: &Value,
        variant: Variant,
    ) -> Option<String> {
        match self.render(owner, key, args, variant, false) {
            Ok(text) => Some(text),
            Err(Failure::Missing) => {
                self.warn(format!("Missing message: {owner}/{key}"));
                Some(key.to_owned())
            }
            Err(Failure::Arguments) => {
                self.warn(format!("Invalid parameters: {owner}/{key}"));
                None
            }
        }
    }

    pub fn try_format(&self, owner: &str, key: &str, args: &Value) -> Option<String> {
        self.try_format_variant(owner, key, args, Variant::default())
    }

    pub fn try_format_variant(
        &self,
        owner: &str,
        key: &str,
        args: &Value,
        variant: Variant,
    ) -> Option<String> {
        self.render(owner, key, args, variant, false).ok()
    }

    /// Preserve authored markup and escape every string substitution. Custom
    /// formatters return plain text, so their entire result is escaped.
    pub fn try_format_markup(
        &self,
        owner: &str,
        key: &str,
        args: &Value,
        variant: Variant,
    ) -> Option<String> {
        self.render(owner, key, args, variant, true).ok()
    }

    fn render(
        &self,
        owner: &str,
        key: &str,
        args: &Value,
        variant: Variant,
        markup: bool,
    ) -> Result<String, Failure> {
        let record = self
            .records
            .get(owner)
            .and_then(|entries| entries.get(key))
            .ok_or(Failure::Missing)?;
        let contract = record.contract.as_ref().ok_or(Failure::Missing)?;
        if !args.is_null()
            && args
                .as_object()
                .is_none_or(|m| m.len() > gatekit_sdk::MAX_PARAMETERS)
            || !contract.types.iter().all(|(name, kind)| {
                args.get(name).is_some_and(|v| {
                    kind.accepts(v)
                        && v.as_str()
                            .is_none_or(|s| s.len() <= MAX_TEXT && !s.contains('\0'))
                })
            })
        {
            return Err(Failure::Arguments);
        }
        for language in 0..self.languages.len() {
            for form in [
                Some(variant),
                (variant != Variant::default()).then(Variant::default),
            ]
            .into_iter()
            .flatten()
            {
                for layer in record.candidates(form, language) {
                    let text = match &layer.message.body {
                        Body::Text(template) => template.format(args, markup),
                        Body::Plural { selector, forms } => layer
                            .rules
                            .as_ref()
                            .and_then(|rules| rules.category(args.get(selector)?))
                            .and_then(|category| forms.get(category).or_else(|| forms.get("other")))
                            .and_then(|template| template.format(args, markup)),
                        Body::Formatter(id) => match self.invoke(layer, id, args, form) {
                            Ok(text) if markup => escape(&text),
                            Ok(text) => Some(text),
                            Err(reason) => {
                                self.warn(format!(
                                    "{} {}: formatter {id} for {owner}/{key} failed ({reason:.256})",
                                    layer.source, self.languages[language]
                                ));
                                continue;
                            }
                        },
                    };
                    if let Some(text) = text {
                        return Ok(text);
                    }
                    self.warn(format!(
                        "{} {}: cannot format {owner}/{key}",
                        layer.source, self.languages[language]
                    ));
                }
            }
        }
        Err(Failure::Missing)
    }

    fn invoke(
        &self,
        layer: &Layer,
        id: &str,
        args: &Value,
        variant: Variant,
    ) -> Result<String, String> {
        let formatter = self
            .formatter
            .as_ref()
            .filter(|_| layer.active)
            .ok_or("inactive")?;
        let selected = Value::Object(
            layer
                .message
                .names
                .iter()
                .map(|k| (k.clone(), args[k].clone()))
                .collect(),
        );
        let text = formatter.format(FormatRequest {
            source: &layer.source,
            language: &self.languages[layer.language],
            id,
            variant,
            args: &selected,
        })?;
        if text.len() > MAX_TEXT || text.contains('\0') {
            return Err("Invalid or oversized formatter result".into());
        }
        Ok(text)
    }

    pub fn handle(&self, owner: &str, key: &str) -> Option<&str> {
        self.records
            .get(owner)?
            .get(key)?
            .export
            .as_ref()?
            .handle
            .as_deref()
    }

    /// All candidates for comparison against native PAKs in profile order.
    pub fn export_layers(&self) -> Result<Vec<Export>, String> {
        let mut exports = Vec::new();
        for (owner, records) in &self.records {
            for (key, record) in records {
                let (handle, version, params) = if owner == "bg3" {
                    (key.as_str(), 1, &[][..])
                } else if let Some(spec) = &record.export {
                    (
                        spec.handle.as_deref().ok_or("Missing export handle")?,
                        spec.version,
                        spec.params.as_slice(),
                    )
                } else {
                    continue;
                };
                for &variant in record.forms.keys() {
                    for (language, tag) in self.languages.iter().enumerate() {
                        if variant != Variant::default()
                            && language != 0
                            && record
                                .candidates(Variant::default(), language - 1)
                                .next()
                                .is_some()
                        {
                            // A translated default form takes precedence over a
                            // gender-specific form in a fallback language.
                            break;
                        }
                        for layer in record.candidates(variant, language) {
                            let Body::Text(template) = &layer.message.body else {
                                continue;
                            };
                            let text = template
                                .export(params)
                                .ok_or_else(|| format!("Invalid parameters for {owner}/{key}"))?;
                            let entry = Entry {
                                handle: handle.to_owned(),
                                version,
                                text,
                            };
                            entry.validate()?;
                            exports.push(Export {
                                entry,
                                variant,
                                owner: owner.clone(),
                                key: key.clone(),
                                source: layer.source.to_string(),
                                language: tag.clone(),
                                language_rank: language,
                                layer: layer.order,
                            });
                        }
                    }
                }
            }
        }
        Ok(exports)
    }

    /// Resolve owner declarations and explicit BG3 overrides together.
    pub fn exports(&self) -> Result<Vec<Export>, String> {
        self.exports_with_base(|_| Ok(None))
    }

    /// Consult the reference game data only for handles without an owner declaration.
    pub fn exports_with_base(
        &self,
        version: impl Fn(&str) -> Result<Option<u16>, String>,
    ) -> Result<Vec<Export>, String> {
        let mut winners = BTreeMap::new();
        let mut versions = BTreeMap::new();
        let mut defaults = BTreeMap::new();
        for export in self.export_layers()? {
            let id = (export.entry.handle.clone(), export.variant);
            let rank = (export.language_rank, std::cmp::Reverse(export.layer));
            if export.owner != "bg3"
                && versions
                    .get(&id)
                    .is_none_or(|(previous, _)| *previous > rank)
            {
                versions.insert(id.clone(), (rank, export.entry.version));
            }
            if let Some((previous, _)) = winners.get(&id) {
                if *previous == rank {
                    return Err(format!(
                        "Multiple definitions for {} at the same position",
                        id.0
                    ));
                }
                if *previous < rank {
                    continue;
                }
            }
            if export.variant == Variant::default() {
                defaults.insert(id.0.clone(), export.language_rank);
            }
            winners.insert(id, (rank, export));
        }
        winners
            .into_iter()
            // A direct BG3 override and a package key can name the same handle.
            // Apply language priority again after joining those declarations.
            .filter(|((handle, _), (_, export))| {
                defaults
                    .get(handle)
                    .is_none_or(|rank| export.language_rank <= *rank)
            })
            .map(|(id, (_, mut export))| {
                if export.owner == "bg3" {
                    let declared = versions
                        .get(&id)
                        .or_else(|| versions.get(&(id.0.clone(), Variant::default())));
                    export.entry.version = match declared {
                        Some((_, number)) => *number,
                        None => version(&id.0)?.unwrap_or(export.entry.version),
                    };
                }
                Ok(export)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_preview_respects_language_order_valid_overrides_and_empty_text() {
        let mut catalog = Catalog::new("zh-HK");
        let owner = "example/settings";
        catalog
            .add(owner, "en", r#"{"name":"Title","hint":"Use {{A}}"}"#)
            .unwrap();
        catalog.add(owner, "zh-Hant", r#"{"name":"名稱"}"#).unwrap();
        catalog
            .add(
                "example/translation",
                "zh-Hant",
                r#"{"overrides":{"example/settings":{"name":""}}}"#,
            )
            .unwrap();
        catalog
            .add(
                "example/base",
                "zh",
                r#"{"overrides":{"example/settings":{"name":"標題"}}}"#,
            )
            .unwrap();
        catalog
            .add(
                owner,
                "zh-HK",
                r#"{"name":"{invalid}","variants":{"female":{"name":"本地"}}}"#,
            )
            .unwrap();

        assert_eq!(
            catalog.preview_literal(owner, "name"),
            Some(LiteralPreview {
                source: "example/translation",
                language: "zh-Hant",
                literal: Some(String::new()),
            })
        );
        assert_eq!(
            catalog.preview_literal(owner, "hint"),
            Some(LiteralPreview {
                source: owner,
                language: "en",
                literal: Some("Use {A}".into()),
            })
        );
        assert!(catalog.preview_literal(owner, "missing").is_none());
        assert!(catalog.warnings().is_empty());
    }

    #[test]
    fn literal_preview_keeps_dynamic_winners_without_executing_them() {
        struct Guest;
        impl Formatter for Guest {
            fn format(&self, _: FormatRequest<'_>) -> Result<String, String> {
                panic!("Unexpected guest call");
            }
        }
        let mut catalog = Catalog::new("ru").with_formatter(Arc::new(Guest));
        let owner = "example/settings";
        catalog
            .add(
                owner,
                "en",
                r#"{
                    "name":"Title",
                    "hint":"Use {key}",
                    "items":{"$plural":"n","other":"{n} items"}
                }"#,
            )
            .unwrap();
        catalog
            .add(
                "example/translation",
                "ru",
                r#"{
                    "overrides":{"example/settings":{"name":{"$formatter":"name","params":{}}}}
                }"#,
            )
            .unwrap();
        assert_eq!(
            catalog.preview_literal(owner, "name"),
            Some(LiteralPreview {
                source: "example/translation",
                language: "ru",
                literal: None,
            })
        );
        for key in ["hint", "items"] {
            assert_eq!(catalog.preview_literal(owner, key).unwrap().literal, None);
        }
        assert!(catalog.warnings().is_empty());
    }
}
