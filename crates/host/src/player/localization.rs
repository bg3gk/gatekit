//! Catalogs are built from pinned packages in content order. The writer
//! publishes a complete snapshot before any initializer can query it.
use super::{Context, Package, context, input, sdk};
use gatekit_i18n::{Catalog, Gender, Variant};
use gatekit_session::packages;
use serde_json::{Map, Value};
use std::{
    collections::{BTreeMap, HashMap},
    ffi::c_void,
    io,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock, RwLock},
};

mod formatters;
#[cfg(test)]
mod guest_tests;

type Strings = BTreeMap<Variant, HashMap<String, String>>;

pub(super) struct Messages {
    pub(super) revision: u64,
    catalog: Catalog,
    exports: Strings,
    inputs: Vec<LocaleInput>,
}

#[derive(Clone)]
struct LocaleInput {
    owner: String,
    path: PathBuf,
    replacement: Option<Arc<BTreeMap<String, String>>>,
    formatters: Option<formatters::Module>,
}

impl Messages {
    pub(super) fn load<'a>(
        locale: &str,
        packages: impl Iterator<Item = &'a Package>,
    ) -> io::Result<Self> {
        let paths = packages
            .filter_map(|package| {
                let dir = package.manifest.resources.get("locales")?;
                Some((package, package.root.join(dir)))
            })
            .collect::<Vec<_>>();
        let catalog = Catalog::load(
            locale,
            paths
                .iter()
                .map(|(pkg, dir)| (pkg.manifest.id.as_str(), dir.as_path())),
        )
        .map_err(io::Error::other)?;
        let mut inputs = Vec::with_capacity(paths.len());
        for (package, path) in paths {
            let manifest = &package.manifest;
            let mut input = LocaleInput {
                owner: manifest.id.clone(),
                path,
                replacement: None,
                formatters: None,
            };
            if manifest
                .resources
                .contains_key(gatekit_packages::LOCALE_FORMATTERS)
                && catalog.requires_formatter(&manifest.id)
            {
                let mut pinned = packages::pin(package)?;
                // Static validation succeeded. Failure to instantiate a guest
                // leaves the ordinary translations and lower layers usable.
                match formatters::load(&mut pinned, manifest) {
                    Ok(module) => input.formatters = Some(module),
                    Err(e) => eprintln!("{}: locale formatters unavailable: {e}", manifest.id),
                }
            }
            inputs.push(input);
        }
        Self::with_inputs(catalog, inputs)
    }

    fn with_inputs(catalog: Catalog, inputs: Vec<LocaleInput>) -> io::Result<Self> {
        let catalog = formatters::attach(catalog, &inputs)?;
        Ok(Self {
            inputs,
            ..Self::new(catalog)?
        })
    }

    pub(super) fn new(catalog: Catalog) -> io::Result<Self> {
        let mut exports = Strings::new();
        for record in catalog.exports().map_err(io::Error::other)? {
            exports
                .entry(record.variant)
                .or_default()
                .insert(record.entry.handle, record.entry.text);
        }
        Ok(Self {
            revision: 1,
            catalog,
            exports,
            inputs: Vec::new(),
        })
    }
}

#[derive(Default)]
pub(crate) struct Service {
    // An empty prepared output means that every native lookup falls
    // through to the game. Only an unprepared client uses raw exports.
    published: Option<Strings>,
    game: OnceLock<HashMap<String, String>>,
    active: RwLock<Option<Arc<Messages>>>,
}

impl Service {
    /// A developer can inspect a literal without entering a package formatter.
    /// Keep the revision and the selected layer in the same publication.
    pub(crate) fn preview(&self, owner: &str, key: &str) -> Option<Value> {
        let active = self.active.read().ok()?.clone()?;
        let mut value = serde_json::json!({
            "package":owner, "key":key, "revision":active.revision,
            "locale":active.catalog.locale()
        });
        match active.catalog.preview_literal(owner, key) {
            None => value["status"] = "missing".into(),
            Some(layer) => {
                value["source"] = layer.source.into();
                value["language"] = layer.language.into();
                if let Some(text) = layer.literal {
                    value["status"] = "literal".into();
                    value["text"] = text.into();
                } else {
                    value["status"] = "dynamic".into();
                }
            }
        }
        Some(value)
    }

    /// Build a replacement off the game thread. Content order and prior
    /// successful language edits survive subsequent package reloads.
    pub(super) fn stage(&self, state: &Path, ctx: &Context) -> io::Result<Messages> {
        let folder = super::reload::folder(state, "ReloadCatalog", &ctx.id)?;
        self.replacement(&ctx.release.manifest, &packages::verify(&folder)?)
    }

    fn replacement(
        &self,
        installed: &packages::Manifest,
        staged: &Package,
    ) -> io::Result<Messages> {
        let (locale, mut inputs) = {
            let active = self
                .active
                .read()
                .map_err(|_| io::Error::other("Catalog unavailable"))?;
            let current = active
                .as_ref()
                .ok_or_else(|| io::Error::other("No active catalog"))?;
            (current.catalog.locale().to_owned(), current.inputs.clone())
        };
        let target = inputs
            .iter()
            .position(|v| v.owner == installed.id)
            .ok_or_else(|| io::Error::other("No active package translations"))?;
        let mut manifest = staged.manifest.clone();
        // Verification derives these two fields from the English master.
        manifest.title.clone_from(&installed.title);
        manifest.description.clone_from(&installed.description);
        if &manifest != installed {
            return Err(io::Error::other(
                "Installed and staged catalog manifests differ",
            ));
        }
        let mut pinned = packages::pin(staged)?;
        let sources = pinned.locale_sources(&staged.manifest, &locale)?;
        inputs[target].replacement = Some(Arc::new(sources));
        let mut catalog = Catalog::new(&locale);
        for input in &inputs {
            if let Some(sources) = &input.replacement {
                for (lang, text) in sources.iter() {
                    catalog
                        .add(&input.owner, lang, text)
                        .map_err(io::Error::other)?;
                }
            } else {
                catalog
                    .add_dir(&input.owner, &input.path)
                    .map_err(io::Error::other)?;
            }
        }
        if let Some(diagnostic) = catalog.diagnostics().into_iter().next() {
            return Err(io::Error::other(diagnostic));
        }
        inputs[target].formatters = catalog
            .requires_formatter(&installed.id)
            .then(|| formatters::load(&mut pinned, &staged.manifest))
            .transpose()?;
        Messages::with_inputs(catalog, inputs)
    }

    pub(super) fn prepared(plan: &super::Plan) -> io::Result<Self> {
        Ok(Self {
            published: Some(gatekit_session::localization::published_strings(plan)?),
            ..Self::default()
        })
    }

    fn game_text(&self, handle: &str) -> Option<&String> {
        // Only a caller explicitly requesting native text pays for indexing
        // the game's archives. A failed lookup never retries on each frame.
        self.game
            .get_or_init(|| {
                super::LAUNCH
                    .get()
                    .and_then(Option::as_ref)
                    .and_then(|plan| gatekit_session::localization::game_strings(plan).ok())
                    .unwrap_or_default()
            })
            .get(handle)
    }

    pub(super) fn publish(&self, messages: Messages) -> io::Result<()> {
        let mut active = self
            .active
            .write()
            .map_err(|_| io::Error::other("Catalog unavailable"))?;
        if active
            .as_ref()
            .is_some_and(|previous| previous.catalog.locale() != messages.catalog.locale())
        {
            return Err(io::Error::other("Game language changed during the session"));
        }
        *active = Some(Arc::new(messages));
        Ok(())
    }

    pub(super) fn query(&self, id: &str, kind: u32, key: &str, args: &Value) -> Option<String> {
        if key.chars().any(char::is_control)
            || (kind & !sdk::VARIANT_MASK != sdk::MESSAGE && !args.is_null())
        {
            return None;
        }
        // Retain the complete generation, never the publication lock, while
        // executing a formatter or reading a native lookup.
        let active = self.active.read().ok()?.clone()?;
        let Messages {
            catalog, exports, ..
        } = active.as_ref();
        let gender = |bits: u32| match bits & 3 {
            0 => Some(Gender::Male),
            1 => Some(Gender::Female),
            2 => Some(Gender::Neutral),
            _ => None,
        };
        let form = Variant {
            speaker: gender(kind >> sdk::SPEAKER_SHIFT)?,
            listener: gender(kind >> sdk::LISTENER_SHIFT)?,
        };
        match kind & !sdk::VARIANT_MASK {
            sdk::LOCALE if kind == sdk::LOCALE && key.is_empty() => {
                Some(catalog.locale().to_owned())
            }
            sdk::GAME_TEXT if (1..=64).contains(&key.len()) => {
                // Preparation resolves the profile order and language fallback.
                // An omitted handle can intentionally keep the active stock
                // translation over an English-only override.
                let strings = self.published.as_ref().unwrap_or(exports);
                let lookup = |variant| strings.get(&variant)?.get(key);
                lookup(form)
                    .or_else(|| lookup(Variant::default()))
                    .or_else(|| self.game_text(key))
                    .cloned()
            }
            sdk::HANDLE | sdk::MESSAGE => {
                let (owner, path) = key.rsplit_once('/').unwrap_or((id, key));
                if path.len() > 512
                    || path.split('.').any(str::is_empty)
                    || !sdk::valid_package_id(owner)
                {
                    return None;
                }
                if kind & !sdk::VARIANT_MASK == sdk::HANDLE {
                    if kind != sdk::HANDLE {
                        return None;
                    }
                    return catalog.handle(owner, path).map(str::to_owned);
                }
                catalog.checked_format_variant(owner, path, args, form)
            }
            _ => None,
        }
    }
}

unsafe fn arguments(args: *const sdk::Parameter, count: usize) -> Option<Value> {
    if count == 0 {
        return Some(Value::Null);
    }
    if args.is_null() || !args.is_aligned() || count > sdk::MAX_PARAMETERS {
        return None;
    }
    let mut params = Map::new();
    for i in 0..count {
        // Check the supplied size before reading the rest of each record.
        let arg = unsafe { args.add(i) };
        if unsafe { (*arg).size } != size_of::<sdk::Parameter>() as u32 {
            return None;
        }
        let arg = unsafe { &*arg };
        let name = unsafe { input(arg.name, arg.name_len) }?;
        if name.is_empty() || name.chars().any(char::is_control) || params.contains_key(name) {
            return None;
        }
        let value = match arg.kind {
            sdk::TEXT => {
                Value::from(unsafe { input(arg.text, arg.text_len) }.filter(|s| !s.contains('\0'))?)
            }
            sdk::INTEGER => Value::from(arg.bits as i64),
            sdk::BOOLEAN if arg.bits <= 1 => Value::from(arg.bits != 0),
            sdk::NUMBER => Value::Number(serde_json::Number::from_f64(f64::from_bits(arg.bits))?),
            _ => return None,
        };
        params.insert(name.to_owned(), value);
    }
    Some(Value::Object(params))
}

pub(super) unsafe extern "C" fn localize(
    raw: *mut c_void,
    kind: u32,
    key: *const u8,
    len: usize,
    args: *const sdk::Parameter,
    count: usize,
    out: *mut u8,
    capacity: usize,
) -> usize {
    fn query(ctx: &Context, kind: u32, key: &str, args: Value) -> Option<String> {
        if ctx.capabilities & sdk::CAN_LOCALIZE == 0 {
            return None;
        }
        ctx.services.localization.query(&ctx.id, kind, key, &args)
    }
    let Ok(Some(result)) = std::panic::catch_unwind(|| unsafe {
        query(
            context(raw)?,
            kind,
            input(key, len)?,
            arguments(args, count)?,
        )
    }) else {
        return sdk::UNAVAILABLE;
    };
    if !out.is_null() && capacity >= result.len() {
        unsafe { std::ptr::copy_nonoverlapping(result.as_ptr(), out, result.len()) };
    }
    result.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn catalog_queries_distinguish_missing_keys_invalid_arguments_and_empty_text() -> io::Result<()>
    {
        const OWNER: &str = "example/items";
        let mut catalog = Catalog::new("ru-RU");
        catalog
            .add(
                OWNER,
                "en",
                r#"{
            "label":{"$text":"Item {n}","params":{"n":"integer"}},
            "title":"Items",
            "empty":"intentional",
            "exports":{"title":{"version":2}}
        }"#,
            )
            .map_err(io::Error::other)?;
        catalog
            .add(
                OWNER,
                "ru",
                r#"{
            "label":{"$plural":"n","few":"{n} предмета","other":"{n} предметов"},
            "title":"Предметы",
            "variants":{"female.neutral":{"title":"Надето"}}
        }"#,
            )
            .map_err(io::Error::other)?;
        catalog
            .add(
                "example/overlay",
                "ru",
                r#"{
            "overrides":{"example/items":{"empty":"","title":"Вещи"}}
        }"#,
            )
            .map_err(io::Error::other)?;
        let service = Service::default();
        let query = |kind, key: &str, args: &Value| service.query(OWNER, kind, key, args);
        let text = |key: &str| query(sdk::MESSAGE, key, &Value::Null);
        assert_eq!(text("title"), None);
        service.publish(Messages::new(catalog)?)?;
        assert_eq!(
            query(sdk::LOCALE, "", &Value::Null).as_deref(),
            Some("ru-RU")
        );
        assert_eq!(text("missing.path").as_deref(), Some("missing.path"));
        assert_eq!(text("example/items/title").as_deref(), Some("Вещи"));
        assert_eq!(text("empty").as_deref(), Some(""));
        assert_eq!(text("label"), None);
        assert_eq!(query(sdk::MESSAGE, "label", &json!({"n":"2"})), None);
        assert_eq!(query(sdk::MESSAGE, "label", &json!({"n":2.5})), None);
        assert_eq!(
            query(
                sdk::MESSAGE,
                "label",
                &json!({"n":9_007_199_254_740_993_i64})
            ),
            Some("9007199254740993 предмета".into())
        );
        let flags = (1 << sdk::SPEAKER_SHIFT) | (2 << sdk::LISTENER_SHIFT);
        let handle = query(sdk::HANDLE, "title", &Value::Null).unwrap();
        assert_eq!(
            query(sdk::MESSAGE | flags, "title", &Value::Null).as_deref(),
            Some("Надето")
        );
        assert_eq!(
            query(sdk::GAME_TEXT | flags, &handle, &Value::Null).as_deref(),
            Some("Надето")
        );
        for (kind, key) in [
            (sdk::MESSAGE, "bad/path"),
            (sdk::MESSAGE, ".title"),
            (sdk::MESSAGE, "a..b"),
            (sdk::MESSAGE, "x\0y"),
            (sdk::MESSAGE, ""),
            (sdk::HANDLE | flags, "title"),
            (sdk::LOCALE | flags, ""),
            (sdk::MESSAGE | (3 << sdk::SPEAKER_SHIFT), "title"),
            (sdk::MESSAGE | (3 << sdk::LISTENER_SHIFT), "title"),
        ] {
            assert_eq!(query(kind, key, &Value::Null), None);
        }
        assert_eq!(query(sdk::HANDLE, "title", &json!({"n":2})), None);
        assert!(service.publish(Messages::new(Catalog::new("de"))?).is_err());
        assert_eq!(text("title").as_deref(), Some("Вещи"));
        Ok(())
    }

    #[test]
    fn native_input_rejects_invalid_records_and_preserves_signed_integers() {
        let parameter = |kind, bits| sdk::Parameter {
            size: size_of::<sdk::Parameter>() as u32,
            kind,
            name: b"n".as_ptr(),
            name_len: 1,
            text: b"a\0b".as_ptr(),
            text_len: 3,
            bits,
        };
        let parse = |args: &[sdk::Parameter]| unsafe { arguments(args.as_ptr(), args.len()) };
        assert_eq!(parse(&[]), Some(Value::Null));
        assert_eq!(
            parse(&[parameter(sdk::INTEGER, i64::MIN as u64)]),
            Some(json!({"n":i64::MIN}))
        );
        assert_eq!(
            parse(&[parameter(sdk::INTEGER, 1), parameter(sdk::INTEGER, 2)]),
            None
        );
        for invalid in [
            parameter(sdk::NUMBER, f64::NAN.to_bits()),
            parameter(sdk::NUMBER, f64::INFINITY.to_bits()),
            parameter(sdk::BOOLEAN, 2),
            parameter(sdk::TEXT, 0),
            parameter(0, 0),
            sdk::Parameter {
                size: 0,
                ..parameter(sdk::INTEGER, 1)
            },
            sdk::Parameter {
                name_len: 0,
                ..parameter(sdk::INTEGER, 1)
            },
        ] {
            assert_eq!(parse(&[invalid]), None);
        }
        assert_eq!(unsafe { arguments(std::ptr::null(), 1) }, None);
        let excessive: Vec<_> = (0..=sdk::MAX_PARAMETERS)
            .map(|_| parameter(sdk::INTEGER, 1))
            .collect();
        assert_eq!(parse(&excessive), None);
    }

    #[test]
    fn prepared_handle_winner_precedes_unmerged_catalog_exports() -> io::Result<()> {
        let mut catalog = Catalog::new("en");
        catalog
            .add(
                "example/items",
                "en",
                r#"{"title":"Package","exports":{"title":{"version":1}}}"#,
            )
            .map_err(io::Error::other)?;
        let handle = catalog.handle("example/items", "title").unwrap().to_owned();
        let mut published = Strings::new();
        published
            .entry(Variant::default())
            .or_default()
            .insert(handle.clone(), "Archive".into());
        let service = Service {
            published: Some(published),
            ..Service::default()
        };
        service.publish(Messages::new(catalog)?)?;
        assert_eq!(
            service
                .query("example/items", sdk::GAME_TEXT, &handle, &Value::Null)
                .as_deref(),
            Some("Archive")
        );
        assert_eq!(
            service
                .query("example/items", sdk::MESSAGE, "title", &Value::Null)
                .as_deref(),
            Some("Package")
        );
        assert!(service.game.get().is_none());
        Ok(())
    }

    #[test]
    fn omitted_english_override_preserves_active_stock_translation() -> io::Result<()> {
        let handle = "h297f1716g8822g481fgb2bcg6c7a0f6f757c";
        for prepared in [false, true] {
            let mut catalog = Catalog::new("ru");
            catalog
                .add(
                    "example/items",
                    "en",
                    r#"{"overrides":{"bg3":{"h297f1716g8822g481fgb2bcg6c7a0f6f757c":"Flame"}}}"#,
                )
                .map_err(io::Error::other)?;
            let service = Service {
                published: prepared.then(Strings::new),
                ..Service::default()
            };
            service
                .game
                .set(HashMap::from([(
                    handle.to_owned(),
                    "Огненный шар".to_owned(),
                )]))
                .unwrap();
            service.publish(Messages::new(catalog)?)?;
            assert_eq!(
                service
                    .query("example/items", sdk::GAME_TEXT, handle, &Value::Null)
                    .as_deref(),
                Some(if prepared {
                    "Огненный шар"
                } else {
                    "Flame"
                })
            );
        }
        Ok(())
    }
}
