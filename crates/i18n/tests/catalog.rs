use gatekit_i18n::{
    BG3_LANGUAGES, Catalog, Entry, FormatRequest, Formatter, Gender, ParameterType, Source,
    Variant, bg3_language, loca, locale_for_game, stable_handle, xml,
};
use serde_json::{Value, json};
use std::sync::Arc;

const MOD: &str = "author/equipment";
const EN: &str = r#"{
    "mod": { "title": "Equipment", "description": "Show your equipment." },
    "belt": {
        "count": { "$plural": "count", "one": "{count} item", "other": "{count} items" },
        "title": "Belt",
        "text": "<LSTag>Show {count}</LSTag> for {name}"
    },
    "exports": {
        "belt.title": { "version": 7 },
        "belt.text": { "params": ["count", "name"], "handle": "custom" }
    }
}"#;
const RU: &str = r#"{
    "belt": {
        "title": "Пояс",
        "text": "{name}, <LSTag>показать {count}</LSTag>",
        "count": {
            "$plural": "count",
            "one": "{count} предмет",
            "few": "{count} предмета",
            "other": "{count} предметов"
        }
    },
    "variants": { "female.neutral": { "belt": { "title": "На поясе" } } }
}"#;

fn catalog(locale: &str) -> Catalog {
    let mut cat = Catalog::new(locale);
    cat.add(MOD, "en", EN).unwrap();
    cat.add(MOD, "ru", RU).unwrap();
    cat
}

#[test]
fn static_preview_and_invalid_input() {
    let source = Source::parse(
        r#"{
            "mod":{"title":"Belt\u0020ui","description":"Show \"things\""},
            "status":{"$formatter":"status","params":{"name":"text"}}
        }"#,
    )
    .unwrap();
    assert_eq!(source.literal("mod.title"), Some("Belt ui"));
    assert_eq!(source.literal("mod.description"), Some("Show \"things\""));
    assert_eq!(source.literal("status"), None);
    assert_eq!(
        source.keys().collect::<Vec<_>>(),
        ["mod.description", "mod.title", "status"]
    );
    assert_eq!(
        source.parameter_types("status").unwrap()["name"],
        ParameterType::Text
    );
    for invalid in [
        r#"{"title":"a","title":"b"}"#,
        r#"{"a":{"title":"a","ti\u0074le":"b"}}"#,
        r#"{"a.b":"bad"}"#,
        r#"{"a":["bad"]}"#,
        r#"{"a":null}"#,
        r#"{"mod":{"title":{"$formatter":"bad","params":{}}}}"#,
        r#"{"mod":{"title":"{name}"}}"#,
        r#"{"a":"b"} {}"#,
        r#"{"a":"\u0000"}"#,
        r#"{"a":"{bad key}"}"#,
        r#"{"a":"{name}","exports":{"a":{"params":["other"]}}}"#,
        r#"{"a":"{name}","exports":{"a":{"params":["name","name"]}}}"#,
        r#"{"a":"name","exports":{"a":{"version":65536}}}"#,
        r#"{"a":{"$formatter":"id","params":{}}, "exports":{"a":{}}}"#,
        r#"{"a":{"$formatter":"id","params":{"n":"function"}}}"#,
        r#"{"a":{"$formatter":"id","params":{},"unknown":"x"}}"#,
        r#"{"a":{"$text":"{x}","params":{"y":"number"}}}"#,
        r#"{"a":{"$plural":"n","one":"single"}}"#,
        r#"{"a":{"$plural":"n","other":"x","several":"y"}}"#,
        r#"{"variants":{"female":{},"female.male":{}}}"#,
        r#"{"overrides":{"bg3":{"abc":"{number}"}}}"#,
        r#"{"overrides":{"unknown":"bad"}}"#,
    ] {
        assert!(Source::parse(invalid).is_err(), "{invalid}")
    }
    let nested = format!("{}\"value\"{}", "{\"k\":".repeat(34), "}".repeat(34));
    assert!(Source::parse(&nested).is_err());
    assert!(Source::parse(&" ".repeat(gatekit_i18n::SOURCE_LIMIT + 1)).is_err());
}

#[test]
fn local_references_are_static_bounded_and_share_the_template_contract() {
    let src = r#"{
        "label": { "$ref": "nested.label" },
        "nested": { "label": { "$ref": "full" } },
        "full": { "$text": "{n} {{units}}", "params": { "n": "integer" } },
        "exports": { "label": { "params": ["n"] } }
    }"#;
    let mut c = Catalog::new("en");
    c.add(MOD, "en", src).unwrap();
    assert_eq!(
        c.format(MOD, "label", &json!({"n": u64::MAX})),
        format!("{} {{units}}", u64::MAX)
    );
    assert_eq!(c.try_format(MOD, "label", &json!({"n":"2"})), None);
    assert_eq!(c.exports().unwrap()[0].entry.text, "[1] {units}");
    for invalid in [
        r#"{"a":{"$ref":"a"}}"#,
        r#"{"a":{"$ref":"b"},"b":{"$ref":"a"}}"#,
        r#"{"a":{"$ref":"missing"}}"#,
        r#"{"a":{"$ref":"b"},"b":{"$formatter":"b","params":{}}}"#,
        r#"{"a":{"$ref":"overrides.bg3.h"},"overrides":{"bg3":{"h":"A"}}}"#,
        r#"{"a":"A","mod":{"title":{"$ref":"a"}}}"#,
    ] {
        assert!(Source::parse(invalid).is_err(), "{invalid}");
    }
    let mut terms = json!({"key0":"value"});
    for i in 1..=32 {
        terms[format!("key{i}")] = json!({"$ref":format!("key{}", i-1)});
    }
    Source::parse(&terms.to_string()).unwrap();
    terms["next"] = json!({"$ref":"key32"});
    assert!(Source::parse(&terms.to_string()).is_err());
}

#[test]
fn markup_encodes_substitutions_and_preserves_the_authored_template() {
    let c = catalog("en");
    let args = json!({"count": 2, "name": "<tag>&'\""});
    let markup = |args: &Value| c.try_format_markup(MOD, "belt.text", args, Variant::default());
    assert_eq!(
        c.format(MOD, "belt.text", &args),
        "<LSTag>Show 2</LSTag> for <tag>&'\""
    );
    assert_eq!(
        markup(&args).unwrap(),
        "<LSTag>Show 2</LSTag> for &lt;tag&gt;&amp;&apos;&quot;"
    );
    assert_eq!(markup(&json!({"count": 1, "name": "\u{7}"})), None);
    assert_eq!(
        markup(&json!({"count": 1, "name": "&".repeat(14000)})),
        None
    );
    assert_eq!(
        markup(&json!({"count": 1, "name": "x".repeat(65536)})),
        None
    );
}

#[test]
fn an_exported_template_cannot_become_dynamic_in_a_later_layer() {
    let mut c = catalog("en");
    c.add(
        MOD,
        "en",
        r#"{"belt":{"title":{"$formatter":"test","params":{}}}}"#,
    )
    .unwrap();
    assert_eq!(c.text(MOD, "belt.title"), "Belt");
    assert_eq!(c.diagnostics().len(), 1);
    assert_eq!(c.contributions().filter(|entry| !entry.valid).count(), 1);
    assert!(c.warnings().is_empty());
}

#[test]
fn card_validation_applies_to_owners_overlays_and_variants() {
    let exported = r#"{"title":"Title","exports":{"title":{}}}"#;
    Source::parse_for_language("en", exported).unwrap();
    assert!(Source::parse_for_language("ru", exported).is_err());
    let valid = r#"{"overrides":{"author/equipment":{
        "mod":{"title":"Название","description":"Первая строка\nВторая строка"}
    }}}"#;
    let overlay = Source::parse_for_language("ru", valid).unwrap();
    assert!(!overlay.has_owned_messages());
    assert!(overlay.has_overrides());
    for invalid in [
        valid.replace("Название", "  "),
        valid.replace("Название", "A\\nB"),
        valid.replace("Название", &"Я".repeat(129)),
        valid.replace("Первая строка", &"x".repeat(16 << 10)),
        r#"{"variants":{"female":{"mod":{"description":"\u0001"}}}}"#.into(),
    ] {
        assert!(Source::parse_for_language("ru", &invalid).is_err());
    }
    Source::parse_for_language("ru", &valid.replace("Название", &"Я".repeat(128))).unwrap();
}

#[test]
fn region_precedes_matching_chinese_script_then_parent_language() {
    for (region, script, text) in [
        ("zh-CN", "zh-Hans", "简体"),
        ("zh-SG", "zh-Hans", "简体"),
        ("zh-TW", "zh-Hant", "繁體"),
        ("zh-HK", "zh-Hant", "繁體"),
        ("zh-MO", "zh-Hant", "繁體"),
    ] {
        let mut c = Catalog::new(region);
        assert_eq!(
            c.fallbacks().collect::<Vec<_>>(),
            [region, script, "zh", "en"]
        );
        c.add(MOD, "en", EN).unwrap();
        c.add(MOD, "zh", r#"{"belt":{"title":"中文"}}"#).unwrap();
        c.add(MOD, "zh-Hans", r#"{"belt":{"title":"简体"}}"#)
            .unwrap();
        c.add(MOD, "zh-Hant", r#"{"belt":{"title":"繁體"}}"#)
            .unwrap();
        assert_eq!(c.text(MOD, "belt.title"), text);
        c.add(MOD, region, r#"{"belt":{"title":"Local"}}"#).unwrap();
        assert_eq!(c.text(MOD, "belt.title"), "Local");
        assert_eq!(c.text(MOD, "mod.title"), "Equipment");
    }
    assert_eq!(
        Catalog::new("zh-Hans-TW").fallbacks().collect::<Vec<_>>(),
        ["zh-Hans-TW", "zh-Hans", "zh", "en"]
    );
}

#[test]
fn typed_parameters_are_checked_against_the_english_contract() {
    let mut c = Catalog::new("ru");
    c.add(
        MOD,
        "en",
        r#"{"a":{"$text":"{name} {n}", "params":{"name":"text","n":"integer"}}}"#,
    )
    .unwrap();
    c.add(MOD, "ru", r#"{"a":"{n} — {name}"}"#).unwrap();
    c.add(
        MOD,
        "ru",
        r#"{"a":{"$text":"{name} {n}", "params":{"name":"text","n":"boolean"}}}"#,
    )
    .unwrap();
    assert_eq!(c.diagnostics().len(), 1);
    assert_eq!(
        c.format(MOD, "a", &json!({"n":i64::MIN,"name":"Тав"})),
        format!("{} — Тав", i64::MIN)
    );
    assert_eq!(c.try_format(MOD, "a", &json!({"n":1.5,"name":"Тав"})), None);
    assert_eq!(c.try_format(MOD, "a", &json!({"n":1,"name":true})), None);
}

#[test]
fn package_validation_checks_owned_forms_and_defers_overrides_to_layer_resolution() {
    let master = Source::parse_for_language(
        "en",
        r#"{
        "label":"Items", "count":{"$text":"{n}", "params":{"n":"integer"}},
        "exports":{"label":{}}
    }"#,
    )
    .unwrap();
    master.validate_translation(&master).unwrap();
    let validate = |json| {
        Source::parse_for_language("ru", json)
            .unwrap()
            .validate_translation(&master)
    };
    for valid in [
        r#"{}"#,
        r#"{"label":""}"#,
        r#"{"count":{"$plural":"n","other":"{n}"}}"#,
        r#"{"variants":{"female":{"count":"{n}"}}}"#,
        r#"{"overrides":{"unavailable/optional":{"label":"{arg}"},"bg3":{"hID":"[1]"}}}"#,
    ] {
        validate(valid).unwrap();
    }
    for (invalid, reason) in [
        (r#"{"extra":"?"}"#, "Unknown translation target extra"),
        (r#"{"count":"{other}"}"#, "parameter mismatch for count"),
        (
            r#"{"count":{"$text":"{n}","params":{"n":"text"}}}"#,
            "parameter mismatch for count",
        ),
        (
            r#"{"variants":{"female.neutral":{"count":"wrong"}}}"#,
            "count (Female/Neutral)",
        ),
        (
            r#"{"variants":{"male.female":{"label":{"$formatter":"label","params":{}}}}}"#,
            "cannot be exported",
        ),
    ] {
        assert!(validate(invalid).unwrap_err().contains(reason));
    }
    let malformed = Source::parse(r#"{"variants":{"neutral":{"label":"A"}}}"#).unwrap();
    assert!(malformed.validate_translation(&malformed).is_err());
}

#[test]
fn the_sdk_parameter_limit_counts_unique_names_per_message() {
    for count in [gatekit_sdk::MAX_PARAMETERS, gatekit_sdk::MAX_PARAMETERS + 1] {
        let template = (0..count).map(|i| format!("{{x{i}}}")).collect::<String>();
        let fields = (0..count)
            .map(|i| (format!("x{i}"), json!("integer")))
            .collect::<serde_json::Map<_, _>>();
        for value in [
            json!(format!("{template}{{x0}}")),
            json!({"$formatter":"args","params":fields}),
            json!({"$plural":"x0","other":template}),
        ] {
            let result = Source::parse(&json!({"text":value}).to_string());
            if count == gatekit_sdk::MAX_PARAMETERS {
                assert_eq!(result.unwrap().parameters("text").unwrap().len(), count);
            } else {
                assert!(result.unwrap_err().contains("named parameters"));
            }
        }
    }
}

#[test]
fn locale_selection_and_runtime_icu() {
    fn send_sync<T: Send + Sync>() {}
    send_sync::<Catalog>();
    let ru = catalog("ru-RU");
    assert!(ru.diagnostics().is_empty());
    assert_eq!(ru.text(MOD, "mod.description"), "Show your equipment.");
    assert_eq!(ru.text(MOD, "belt.title"), "Пояс");
    let english = catalog("ja");
    for (n, word) in [
        (0, "предметов"),
        (1, "предмет"),
        (2, "предмета"),
        (5, "предметов"),
        (11, "предметов"),
        (14, "предметов"),
        (21, "предмет"),
        (22, "предмета"),
        (25, "предметов"),
        (101, "предмет"),
        (111, "предметов"),
    ] {
        let params = json!({"count":n});
        assert_eq!(ru.format(MOD, "belt.count", &params), format!("{n} {word}"));
        assert_eq!(
            english.format(MOD, "belt.count", &params),
            format!("{n} item{}", if n == 1 { "" } else { "s" })
        );
    }
    let mut pt = catalog("pt-BR");
    pt.add(MOD, "pt", r#"{"belt":{"title":"Cinto"}}"#).unwrap();
    assert_eq!(pt.text(MOD, "belt.title"), "Cinto");
    pt.add(MOD, "pt-BR", r#"{"belt":{"title":"Cinturão"}}"#)
        .unwrap();
    assert_eq!(pt.text(MOD, "belt.title"), "Cinturão");
    assert_eq!(pt.text(MOD, "missing"), "missing");
    assert_eq!(pt.text(MOD, "missing"), "missing");
    assert_eq!(pt.warnings().len(), 1);
}

#[test]
fn manager_catalogs_execute_typed_messages_without_rounding_integers() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../desktop/Locales");
    let catalog = Catalog::load("ru", [(MOD, dir.as_path())]).unwrap();
    assert!(
        catalog.diagnostics().is_empty(),
        "{:?}",
        catalog.diagnostics()
    );
    for (count, ending) in [
        (json!(9007199254740993u64), "часа"),
        (json!(9007199254740995u64), "часов"),
        (json!(9007199254741001u64), "час"),
        (json!(u64::MAX), "часов"),
        (json!(i64::MIN), "часов"),
    ] {
        let formatted = catalog.format(MOD, "date.hours", &json!({"count":count}));
        assert_eq!(formatted, format!("{count} {ending} назад"));
    }
    assert!(catalog.warnings().is_empty());
}

#[test]
fn last_valid_layer_wins_per_language() {
    let mut c = catalog("ru");
    c.add(
        "fix/first",
        "ru",
        r#"{"overrides":{"author/equipment":{"belt":{"title":"Пояс 1"}}}}"#,
    )
    .unwrap();
    c.add("fix/second","ru",r#"{"overrides":{"author/equipment":{"belt":{"title":"Пояс 2"}},"absent/optional":{"title":"Нет"}}}"#).unwrap();
    c.add(
        "fix/third",
        "en",
        r#"{"overrides":{"author/equipment":{"belt":{"title":"Belt 3"}}}}"#,
    )
    .unwrap();
    assert!(c.add(MOD, "ru", "{ bad }").is_err());
    assert_eq!(c.text(MOD, "belt.title"), "Пояс 2");
    assert_eq!(
        c.format(MOD, "belt.count", &json!({"count":23})),
        "23 предмета"
    );
    assert_eq!(c.diagnostics().len(), 1);
    assert_eq!(c.try_format("absent/optional", "title", &Value::Null), None);
    c.add(MOD, "ru", r#"{"belt":{"count":"{wrong}"}}"#).unwrap();
    assert_eq!(c.diagnostics().len(), 2);
    assert_eq!(
        c.format(MOD, "belt.count", &json!({"count":1})),
        "1 предмет"
    );
    c.add(MOD, "ru", r#"{"belt":{"title":"Пояс 4"}}"#).unwrap();
    assert_eq!(c.text(MOD, "belt.title"), "Пояс 4");
}

struct Local;
impl Formatter for Local {
    fn format(&self, request: FormatRequest<'_>) -> Result<String, String> {
        assert_eq!(request.source, "translator/custom");
        assert_eq!(request.language, "ru");
        assert_eq!(request.variant, Variant::default());
        assert_eq!(request.args, &json!({"count":u64::MAX}));
        match request.id {
            "exact" => Ok(format!("<Всего {}>", request.args["count"])),
            "large" => Ok("x".repeat(65537)),
            "nul" => Ok("\0".into()),
            _ => Err("Offline".into()),
        }
    }
}

#[test]
fn only_declared_inputs_reach_an_active_formatter_and_failures_fall_back() {
    let args = json!({"count":u64::MAX,"extra":"unused"});
    for id in ["unavailable", "large", "nul", "exact"] {
        let mut c = catalog("ru");
        let content = json!({"overrides":{MOD:{"belt":{"count":{
            "$formatter":id,"params":{"count":"number"}
        }}}}});
        c.add("translator/custom", "ru", &content.to_string())
            .unwrap();
        assert!(c.diagnostics().is_empty());
        let baseline = format!("{} предметов", u64::MAX);
        assert_eq!(c.format(MOD, "belt.count", &args), baseline);
        assert_eq!(c.warnings().len(), 1);
        let c = c.with_formatter(Arc::new(Local));
        let expected = if id == "exact" {
            format!("<Всего {}>", u64::MAX)
        } else {
            baseline
        };
        assert_eq!(c.format(MOD, "belt.count", &args), expected);
        let markup = c
            .try_format_markup(MOD, "belt.count", &args, Variant::default())
            .unwrap();
        assert_eq!(markup, expected.replace('<', "&lt;").replace('>', "&gt;"));
    }
}

#[test]
fn inspecting_a_package_never_dispatches_a_formatter() -> std::io::Result<()> {
    use std::{
        fs,
        sync::atomic::{AtomicUsize, Ordering},
    };

    #[derive(Default)]
    struct Counter(AtomicUsize);
    impl Formatter for Counter {
        fn format(&self, _: FormatRequest<'_>) -> Result<String, String> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Ok("Готово".into())
        }
    }

    let path = std::env::current_exe()?.with_file_name(format!("catalog-{}", std::process::id()));
    fs::create_dir(&path)?;
    fs::write(path.join("en.json"), r#"{"ready":"Ready"}"#)?;
    fs::write(
        path.join("ru.json"),
        r#"{"ready":{"$formatter":"ready","params":{}}}"#,
    )?;
    let counter = Arc::new(Counter::default());
    let packages = [(MOD, path.as_path())];
    let preview = Catalog::inspect("ru", packages)
        .unwrap()
        .with_formatter(counter.clone());
    let active = Catalog::load("ru", packages)
        .unwrap()
        .with_formatter(counter.clone());
    fs::remove_file(path.join("ru.json"))?;
    fs::remove_file(path.join("en.json"))?;
    fs::remove_dir(&path)?;
    assert!(preview.diagnostics().is_empty());
    assert_eq!(preview.text(MOD, "ready"), "Ready");
    assert_eq!(counter.0.load(Ordering::Relaxed), 0);
    assert_eq!(active.text(MOD, "ready"), "Готово");
    assert_eq!(counter.0.load(Ordering::Relaxed), 1);
    Ok(())
}

#[test]
fn literal_arguments_and_cardinal_decimals() {
    let mut cat = Catalog::new("en");
    cat.add(
        MOD,
        "en",
        r#"{"text":{"$plural":"count","one":"{name} one","other":"{name} other"}}"#,
    )
    .unwrap();
    let raw = "\"} {other}\n\\1\"𐌆";
    assert_eq!(
        cat.format(MOD, "text", &json!({"count":2.5,"name":raw})),
        format!("{raw} other")
    );
    assert!(
        cat.try_format(MOD, "text", &json!({"count":"2.5","name":raw}))
            .is_none()
    );
}

#[test]
fn native_export_and_grammar() {
    let mut c = catalog("ru");
    assert_eq!(
        c.handle(MOD, "belt.title"),
        Some(stable_handle(MOD, "belt.title").as_str())
    );
    assert_eq!(
        c.handle(MOD, "belt.title"),
        catalog("en").handle(MOD, "belt.title")
    );
    let entries = c.exports().unwrap();
    assert_eq!(entries.len(), 3);
    let variant = Variant {
        speaker: Gender::Female,
        listener: Gender::Neutral,
    };
    assert_eq!(
        variant.relative_path("Russian", "mod", "loca"),
        std::path::Path::new("Russian/Gender/Female/mod_to_X.loca")
    );
    assert_eq!(
        c.try_format_variant(MOD, "belt.title", &Value::Null, variant)
            .unwrap(),
        "На поясе"
    );
    assert_eq!(
        entries
            .iter()
            .find(|e| e.variant == variant)
            .unwrap()
            .entry
            .version,
        7
    );
    assert_eq!(
        entries
            .iter()
            .find(|e| e.entry.handle == "custom")
            .unwrap()
            .entry
            .text,
        "[2], <LSTag>показать [1]</LSTag>"
    );
    c.add(
        "fix/third",
        "ru",
        r#"{"overrides":{"bg3":{"custom":"Сменить [1] и [2]"}}}"#,
    )
    .unwrap();
    let entries = c.exports().unwrap();
    assert_eq!(entries.len(), 3);
    let current = entries.iter().find(|e| e.entry.handle == "custom").unwrap();
    assert_eq!(current.source, "fix/third");
    assert_eq!(current.entry.text, "Сменить [1] и [2]");
    assert_eq!(c.text("bg3", "custom"), "Сменить [1] и [2]");
}

#[test]
fn localized_default_and_declared_versions_survive_overlays() {
    let mut catalog = Catalog::new("ru");
    catalog
        .add(
            MOD,
            "en",
            r#"{
        "title":"English", "variants":{"female":{"title":"Female"}},
        "exports":{"title":{"handle":"custom","version":9}}
    }"#,
        )
        .unwrap();
    catalog.add(MOD, "ru", r#"{"title":"Название"}"#).unwrap();
    let female = Variant {
        speaker: Gender::Female,
        ..Default::default()
    };
    assert_eq!(
        catalog.format_variant(MOD, "title", &Value::Null, female),
        "Название"
    );
    let active = catalog.exports().unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].entry.text, "Название");
    catalog
        .add(
            "translator/addition",
            "ru",
            r#"{"overrides":{"bg3":{"custom":"Замена"}}}"#,
        )
        .unwrap();
    let edited = catalog.exports().unwrap();
    assert_eq!(edited[0].entry.version, 9);
    assert_eq!(edited[0].entry.text, "Замена");
}

#[test]
fn localized_handle_override_precedes_a_foreign_variant() {
    let mut c = Catalog::new("ru");
    c.add(
        MOD,
        "en",
        r#"{
        "title":"Title","variants":{"female":{"title":"Female"}},
        "exports":{"title":{"handle":"hTitle","version":8}}
    }"#,
    )
    .unwrap();
    c.add(
        "translation/ru",
        "ru",
        r#"{"overrides":{"bg3":{"hTitle":"Название"}}}"#,
    )
    .unwrap();
    let records = c.exports().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].entry.text, "Название");
    assert_eq!(records[0].entry.version, 8);
}

#[test]
fn reference_versions_only_fill_undeclared_handles() {
    let mut catalog = Catalog::new("ru");
    catalog
        .add(
            MOD,
            "en",
            r#"{
        "first":"First", "second":"Second",
        "exports":{"first":{"handle":"a","version":9},"second":{"handle":"b","version":1}}
    }"#,
        )
        .unwrap();
    catalog
        .add(
            "translator/addition",
            "ru",
            r#"{
        "overrides":{"bg3":{"a":"Один","b":"Два","c":"Три","d":"Четыре"}},
        "variants":{"female":{"overrides":{"bg3":{"a":"Одна"}}}}
    }"#,
        )
        .unwrap();
    let records = catalog
        .exports_with_base(|handle| match handle {
            "c" => Ok(Some(2)),
            "d" => Ok(None),
            _ => Err(format!("Must keep the declared version for {handle}")),
        })
        .unwrap();
    assert_eq!(records.len(), 5);
    for record in records {
        assert_eq!(record.owner, "bg3");
        let expected = match record.entry.handle.as_str() {
            "a" => 9,
            "b" | "d" => 1,
            "c" => 2,
            _ => unreachable!(),
        };
        assert_eq!(record.entry.version, expected);
    }
}

#[test]
fn all_game_languages_preserve_nine_forms_through_xml_and_loca() -> Result<(), String> {
    let genders = [
        (Gender::Male, "male", "", ""),
        (Gender::Female, "female", "Gender/Female/", "_to_F"),
        (Gender::Neutral, "neutral", "Gender/Neutral/", "_to_X"),
    ];
    for (folder, tag) in BG3_LANGUAGES {
        let mut catalog = Catalog::new(tag);
        let mut translations = json!({});
        let mut expected = std::collections::BTreeMap::new();
        for (speaker, s, subdir, _) in genders {
            for (listener, l, _, suffix) in genders {
                let variant = Variant { speaker, listener };
                let label = format!("<LSTag>{tag} · {s} & {l}</LSTag> ");
                let text = format!("{label}{{target}} → {{source}}");
                if variant == Variant::default() {
                    translations["action"] = json!(text);
                } else {
                    translations["variants"][format!("{s}.{l}")] = json!({"action":text});
                }
                let path = format!("{folder}/{subdir}Test{suffix}.xml");
                expected.insert(variant, (path, format!("{label}[2] → [1]")));
            }
        }
        let exports =
            json!({"action":{"handle":"hAction","version":65535,"params":["source","target"]}});
        if tag == "en" {
            translations["exports"] = exports;
        } else {
            let master = json!({"action":"{source} → {target}", "exports":exports});
            catalog.add(MOD, "en", &master.to_string())?;
        }
        catalog.add(MOD, tag, &translations.to_string())?;
        assert!(catalog.diagnostics().is_empty());
        for record in catalog.exports()? {
            let (path, text) = expected.remove(&record.variant).unwrap();
            assert_eq!(record.language, tag);
            assert_eq!(
                record.variant.relative_path(folder, "Test", "xml"),
                std::path::Path::new(&path)
            );
            let xml = xml::write(&[record.entry])?;
            let loca = loca::write(&xml::read(&xml)?)?;
            let entries = loca::read(&loca)?;
            assert_eq!(xml::write(&entries)?, xml);
            assert_eq!(
                entries,
                [Entry {
                    handle: "hAction".into(),
                    version: 65535,
                    text
                }]
            );
        }
        assert!(expected.is_empty(), "{tag} missing {expected:?}");
    }
    Ok(())
}

#[test]
fn resource_roundtrip_and_malformed_tables() {
    let entries = vec![
        Entry {
            handle: "h123".into(),
            version: 1,
            text: "<LSTag Tooltip=\"Fireball\">Огонь & 火</LSTag> [1]\r\n".into(),
        },
        Entry {
            handle: "custom".into(),
            version: 65535,
            text: String::new(),
        },
    ];
    let binary = loca::write(&entries).unwrap();
    assert_eq!(
        &*gatekit_i18n::native_entries(&binary, true, 2).unwrap(),
        entries
    );
    assert!(gatekit_i18n::native_entries(&binary, true, 1).is_err());
    assert_eq!(&binary[..12], b"LOCA\x02\0\0\0\x98\0\0\0");
    assert_eq!(loca::read(&binary).unwrap(), entries);
    for len in 0..binary.len() {
        assert!(loca::read(&binary[..len]).is_err())
    }
    let mut broken = binary.clone();
    broken[8..12].fill(0xff);
    assert!(loca::read(&broken).is_err());
    let xml = xml::write(&entries).unwrap();
    assert_eq!(
        &*gatekit_i18n::native_entries(&xml, false, 2).unwrap(),
        entries
    );
    assert!(gatekit_i18n::native_entries(&xml, false, 1).is_err());
    assert_eq!(xml::read(&xml).unwrap(), entries);
    assert!(
        xml::read(br#"<contentList><content contentuid="h"><div/></content></contentList>"#)
            .is_err()
    );
    assert_eq!(BG3_LANGUAGES.len(), 15);
    for (name, locale) in BG3_LANGUAGES {
        assert_eq!(bg3_language(locale), Some(name));
        assert_eq!(locale_for_game(name), Some(locale));
    }
}
