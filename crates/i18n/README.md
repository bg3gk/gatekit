# GateKit localization

## Translating a mod

To ship a translation with the mod, copy `Locales/en.json` to the target language file and remove its `exports` table. Translate the values and keep the key paths, parameter names and game markup intact. You can reorder named parameters. Omit unfinished keys to use the fallback language. An empty string is a value and can hide the original text.

For a separately distributed translation, start with `examples/translation` from the SDK. Give the package a unique ID and put translated leaves under `overrides` as shown below. Leave the original mod untouched. Enable the translation after the original in the profile's full Mods list.

For a new mod, declare a directory in its manifest.

~~~toml
[package.resources]
locales = "Locales"
~~~

Put one UTF-8 JSON file per language directly in this directory. Use BCP 47 names such as `en.json`, `ru.json`, `es-419.json`, `pt-BR.json`, `zh-Hans.json` and `zh-Hant.json`. An English file defines the package's keys and named parameters. A translation pack that only overrides other owners can omit English.

The exact language tag wins first. When Windows supplies a Chinese region without a script, GateKit tries `zh-Hans` for China and Singapore or `zh-Hant` for Taiwan, Hong Kong and Macao before falling back to `zh` and then `en`. An explicit script in the selected tag takes precedence over the regional convention.

BG3 export recognizes the following 15 tags. Manager can use additional languages. Use a hyphen for regions and scripts. Avoid duplicate filenames that differ only in case.

| Catalog | Game directory | Catalog | Game directory | Catalog | Game directory |
| --- | --- | --- | --- | --- | --- |
| en.json | English | es.json | Spanish | pt-BR.json | BrazilianPortuguese |
| ru.json | Russian | es-419.json | LatinSpanish | zh-Hans.json | Chinese |
| de.json | German | it.json | Italian | zh-Hant.json | ChineseTraditional |
| fr.json | French | tr.json | Turkish | ja.json | Japanese |
| pl.json | Polish | uk.json | Ukrainian | ko.json | Korean |

## Writing messages

This `Locales/en.json` example declares a reusable label, a typed field, a plural and a native export.

~~~json
{
    "mod": {
        "title": "Belt",
        "description": "Choose the items to show on the belt."
    },
    "belt": {
        "title": "Belt items",
        "heading": { "$ref": "belt.title" },
        "equip": {
            "$text": "Equip {item} on {character}",
            "params": { "item": "text", "character": "text" }
        },
        "count": {
            "$plural": "count",
            "one": "{count} item",
            "other": "{count} items"
        }
    },
    "exports": { "belt.equip": { "version": 2, "params": ["item", "character"] } }
}
~~~

A partial `Locales/ru.json` can reorder parameters and select additional plural forms.

~~~json
{
    "belt": {
        "title": "Предметы на поясе",
        "heading": { "$ref": "belt.title" },
        "equip": "{character}, надеть {item}",
        "count": {
            "$plural": "count",
            "one": "{count} предмет",
            "few": "{count} предмета",
            "other": "{count} предметов"
        }
    }
}
~~~

Use nested objects to define messages. Read them by dotted path such as `belt.count`. A lookup in a different owner's catalog includes its package ID, for example `example/belt/belt.title`. A segment cannot contain a dot or slash. The keys `overrides`, `variants` and `exports` at the root have special meanings.

- Use `{name}` for a substitution and doubled braces for literal braces. An ordinary template takes string, number or boolean values. To restrict inputs use `$text` with a complete `params` map of `text`, `integer`, `number` or `boolean`. Preserve the English names even when their order changes.
- Use `$plural` to name a numeric selector. ICU4X applies the selected definition's cardinal rules. The available categories are `zero`, `one`, `two`, `few`, `many` and `other`. Include `other` for missing forms. The selector and the union of fields in all forms determine the parameter set. Exact 64-bit integers retain their low digits.
- Use `$ref` for a local alias of a static template. References resolve within the same file's default owned messages before layering. Keys can then be overridden independently. Cycles, missing targets, dynamic targets and chains longer than 32 references are invalid.
- Keep `mod.title` and `mod.description` literal and nonblank in every layer and grammatical variant. Titles fit on one line within 256 UTF-8 bytes. Descriptions can include line breaks and tabs within 16 KiB.
- A file can contain up to 1 MiB of UTF-8 data. Nesting is limited to 32 levels and paths to 512 bytes. Each message accepts up to 64 distinct named parameters. Templates, text arguments and formatted results are each limited to 64 KiB. Duplicate keys and embedded NULs are rejected.

## Translation packs

Use a client package with its own ID, author, version and locales resource. A data-only translation needs no entry point. A single file can target several packages and a BG3 handle.

~~~json
{
    "overrides": {
        "example/map": { "map": { "title": "Карта" } },
        "example/journal": { "journal": { "title": "Дневник" } },
        "bg3": { "h297f1716g8822g481fgb2bcg6c7a0f6f757c": "Огненная сфера" }
    }
}
~~~

Each leaf competes independently. For Brazilian Portuguese, the resolver tries `pt-BR`, `pt`, then `en`. Within a language the last valid layer in content order wins. A failed formatter falls back to the preceding definition. An unavailable optional target is skipped. Declare required targets as package dependencies. An unresolved lookup using `Catalog::format` returns the key and records a bounded warning. Manager cards use the Manager language. Runtime messages use the active game language.

## Game resources

Declare exports once in English. The ordered parameter list converts named fields to BG3 positions. The Russian example produces `[2], надеть [1]`. Preserve game markup inside templates. The XML writer escapes the complete message for the enclosing document.

When targeting `overrides.bg3` directly, copy native placeholders such as `[1]` exactly. You can move them within the phrase. Check the original handle, version and argument meaning first. A single handle can be shared across unrelated screens. To attach named arguments to an existing handle, the mod author can declare it in English with an explicit version and ordered `params`.

~~~json
{
    "classLabel": "{class} · level {level}",
    "exports": {
        "classLabel": {
            "handle": "hd678d4eeg181fg499dg9e81g2146ab24e03a",
            "version": 1,
            "params": ["level", "class"]
        }
    }
}
~~~

The native template becomes `[2] · level [1]`. On the character sheet the first argument is the level and the second is the class name. The same handle can receive a race name for an NPC. Test both contexts before distributing a replacement.

Generated handles derive from the owner and key, independent of text, language and version. The default version is 1. Plurals and custom formatters have no static LOCA representation.

The root `variants` object groups grammatical forms by speaker and listener. An omitted listener defaults to male. Supply only the keys that change. A variant can also contain `overrides`. GateKit checks the requested pair and then the default pair in each language before moving to the next language.

~~~json
{
    "variants": {
        "female": { "belt": { "title": "..." } },
        "female.neutral": { "belt": { "title": "..." } },
        "male.female": { "belt": { "title": "..." } }
    }
}
~~~

The base file holds the default pair. A female or neutral speaker selects `Gender/Female` or `Gender/Neutral` under the language directory. A female or neutral listener adds `_to_F` or `_to_X` to the filename. See [Larian's localization guide](https://docs.baldursgate3.game/index.php?title=Adding_Localisation) for the game's XML layout. These names describe paths and do not establish precedence between conflicting PAKs.

On build 27290467, both DX11 and Vulkan loaded all nine XML variants of a new Russian handle into the same pools as the corresponding stock translations. To inspect a full set in the Russian game, run the Tadpole example `translated_strings <pid> --handle hb9def755g4caeg430agb710g74914feaffa8` at the main menu. This stock handle has nine distinct v2 forms. Compare their pools with those of your own export by passing a second `--handle`. The repository groups forms by speaker first.

| Speaker | Male listener | Female listener | Neutral listener |
| --- | --- | --- | --- |
| Male | 0 | 1 | 2 |
| Female | 3 | 4 | 5 |
| Neutral | 6 | 7 | 8 |

Pool membership confirms that the game loaded the translated forms. Check the actual speaker and listener in dialogue separately.

## Offline tools

Use `gatekit-i18n.exe` from the Tools archive. The SDK includes the example packages. With Tools on the command path, run the following from the `sdk/` subdirectory of the extracted SDK archive.

~~~text
gatekit-i18n check --complete gatekit/arcana=examples/resources/package/Locales gatekit/frost=examples/overrides/package/Locales
gatekit-i18n bindings gatekit/arcana=examples/resources/package/Locales --output messages.rs
gatekit-i18n handle gatekit/arcana spells.learned --locales examples/resources/package/Locales
gatekit-i18n export --output ArcanaReview --language ru --format xml --stem Arcana --base Russian.pak gatekit/arcana=examples/resources/package/Locales gatekit/frost=examples/overrides/package/Locales
~~~

Replace `Russian.pak` with the path to the installed game's `Data/Localization/Russian/Russian.pak`. Quote the entire `owner=path` argument if a locale directory contains spaces. The check reports three English and four Russian exports. In `ArcanaReview/Localization/Russian/Arcana.xml`, look for the learned spell's `[2]` before `[1]`, the title `Стихийная магия` and the Fireball override `Огненная сфера` at stock version 2.

From the SDK's `sdk` directory, check the sample translation against its base catalog.

~~~text
gatekit-i18n check gatekit/arcana=examples/resources/package/Locales gatekit/russian-spells=examples/translation/package/Locales
~~~

Zero exports are expected for a catalog used entirely through the SDK. The count refers only to native BG3 resources. A standalone override check can report an unknown target if its English contract is missing. Pass the original catalog and all other translation targets to validate their keys. Static checks catch missing keys, invalid syntax and parameter mismatches. Exercise custom Rust formatters in the active mod to test their results.

Supply one or more `publisher/package=path/to/Locales` arguments in content order. Use a new output directory. These commands validate JSON messages without running package code.

~~~text
gatekit-i18n check --complete example/belt=Locales
gatekit-i18n check example/belt=Locales translator/ru=Translations/Locales
gatekit-i18n handle example/belt belt.equip --locales Locales
gatekit-i18n export --output Build --format xml example/belt=Locales
gatekit-i18n export --output Review --format both --language ru example/belt=Locales
gatekit-i18n export --output Translated --format xml --base English.pak example/belt=Locales translator/ru=Translations/Locales
gatekit-i18n convert Review/Localization/Russian/GateKit.loca RoundTrip.xml
~~~

`check` validates keys and parameters in every supplied language. It accepts partial translations by default. Use `--complete` to require all owned English keys in each supplied language. Use `--all-bg3` to require all 15 BG3 catalogs and their complete key sets for each owner. A package that only overrides other owners can still supply a single translation. Include its target catalogs in the same command.

`handle` without `--locales` computes the generated ID only. `export` writes a `Localization` subtree for supported game languages and decodes each file again before writing. Use a single representation for game deployment. `both` is for comparison. Place the exported XML subtree under the existing module's `Data/Mods/<folder>` directory when preparing a standalone mod. The tool never creates a game module.

When overriding existing game handles, provide `--base` with a reference LOCA, XML or language PAK to inherit versions from the default speaker and listener. Without a matching entry, a direct handle override starts at version 1. Explicitly declared versions of a mod's own keys take precedence. If a required handle has conflicting reference versions, select an unambiguous source or declare the version on an owned key. Unused reference handles have no effect.

The standalone command uses the reference only for version numbers. It resolves the catalogs you supplied. GateKit's profile preview additionally inspects active native providers and the game's localized stock text. Check the profile before comparing results from a mixed load order.

Search extracted LOCA or XML files directly, or point the tool at PAKs. From the game's `Data` directory, use these queries to identify ambiguous translations and link descriptions to Stats.

~~~text
gatekit-i18n search Localization/Russian/Russian.pak --base Localization/English.pak --english Hide --exact
gatekit-i18n search Localization/Russian/Russian.pak --text "Огненный шар" --exact
gatekit-i18n search Localization/English.pak --stats Shared.pak --object Projectile_MagicMissile --kind SpellData --exact
gatekit-i18n search Localization/English.pak --handle h297f1716g8822g481fgb2bcg6c7a0f6f757c --source English.pak
~~~

Results are JSON lines with source paths, handle, version and text. English lookup joins on the same handle. `--stats` reads explicit string references in generated Stats text. It does not infer inherited fields or references from compiled game objects. A match in a package shows authored content. Confirm the winning definition in the running game before relying on engine-specific conflict behavior.

## Rust integration

### Native SDK accessors

Run `gatekit-i18n bindings` on the owner's locale directory to generate a Rust module from `en.json`. The generator checks all supplied translations of owned messages, including grammatical variants, before writing output. Use `check` with the other packages to validate cross-package overrides. Omit `--output` for standard output or specify a new file. Place `messages.rs` beside the module that uses it. Only the native `gatekit-sdk` dependency is required to compile the result.

~~~rust
pub mod messages;
use gatekit_sdk::{Client, Gender};
use messages::Messages;

fn learned(client: Client) -> Option<String> {
    client.text_spells_learned("Tav", "Fireball")
}

fn title(client: Client) -> Option<String> {
    (client, Gender::Female, Gender::Neutral).text_spells_title()
}
~~~

Use `client.handle(messages::KEY_SPELLS_LEARNED)` to look up the native handle. Arguments are ordered by parameter name. Explicit `text`, `integer` and `boolean` fields take `&str`, `i64` and `bool`. Numeric selectors and `number` fields accept `i32`, `u32`, `i64` or `f64`. Ordinary fields accept any SDK scalar. The generator reports collisions after converting names to snake case. It limits declarations to 16 MiB. Regenerate when owned keys or their parameter contracts change. Translations and overrides require no rebuild.

### Catalog consumers

Use `Source::parse_for_language` and `Source::literal` to inspect untrusted metadata. `Source::parameter_types` exposes the types inferred or declared for each default message. `Catalog::inspect` resolves packages for inspection and native export without invoking any formatter. `Catalog::load` enables active layers. Both accept a BCP 47 language and ordered pairs of owner and locale directory. Build and validate a replacement before swapping it into a running UI. Retain the current instance on failure.

Call `source.validate_translation(&master)` on every language, including the English master itself. This checks owned variants, parameter types and export constraints while allowing partial translations. Check cross-package overrides with `Catalog::diagnostics` after loading the target catalogs.

~~~rust
let catalog = Catalog::load("ru", [("example/belt", directory)])?;
let text = catalog.format("example/belt", "belt.count", &json!({"count": 23}));
assert_eq!(text, "23 предмета");
~~~

Use `Catalog::try_format_markup` when a destination interprets XML-style markup. This preserves authored markup and encodes substituted text. Use `Catalog::format` or `Catalog::try_format` for plain-text controls.

`Catalog::checked_format_variant` implements the SDK's fallback rule. Missing messages return the requested path with a diagnostic. Missing or mistyped arguments for a known message return `None`, which Host reports as `UNAVAILABLE`. An intentional empty string succeeds with a zero-byte result.

### Rust grammar callbacks

For custom grammar declare a formatter ID and its inputs in the owning package or a translation layer. A translation must accept all calls allowed by the English contract. For a language-specific implementation, put this leaf in its language file and declare the English message with `"$text": "Count: {count}"` and the same `params`.

~~~json
{
    "summary": { "$formatter": "equipment.summary", "params": { "count": "integer" } }
}
~~~

The translation's package adds its private grammar module to `gatekit.toml`. It can also have a separate native or Wasm entry.

~~~toml
[package.resources]
locales = "Locales"
locale_formatters = "Grammar.wasm"
~~~

Build the following Rust library as a release `cdylib` for `wasm32-unknown-unknown` with `gatekit-sdk` as a dependency. Place the resulting module at the declared path and validate the package with `gatekit-validate`.

~~~rust
#![no_std]
use core::fmt;
use gatekit_sdk::{formatter::Request, wasm_formatter, wasm_guest};

wasm_guest!();
wasm_formatter!("equipment.summary", summary);

fn summary(message: Request<'_>, out: &mut dyn fmt::Write) -> fmt::Result {
    match message.integer("count")? {
        0 => out.write_str("Пусто"),
        count => write!(out, "На поясе: {count}"),
    }
}
~~~

Use `message.language`, `message.speaker` and `message.listener` for the selected definition. Read text and signed integers with `text` and `integer`. Use `get` for other values, including exact unsigned integers. The Host supplies only the declared arguments. Return plain text. Markup destinations escape the complete result. Returning `Ok(())` without writing intentionally hides the label. Return `Err(fmt::Error)` to use the next valid layer.

Each ID has one argument schema across the package's languages and grammatical forms. The validator checks every catalog and the compiled exports without executing the module. A module has no imports or start function. Each callback has a private instance and one million fuel units per request. The module shares a 4 MiB linear memory budget across its instances. The encoded request and UTF-8 response must each fit 64 KiB. A trap or malformed reply retires that ID until its package's next successful catalog replacement. Other callbacks remain available. The game archives and Manager previews never execute grammar modules.

For standalone Rust consumers, attach a dispatcher with `Catalog::with_formatter`. Implement `Formatter::format` using `FormatRequest`. Route by the contributing package's `source`, selected `language` and formatter `id`. The request also contains the selected `variant` and only the declared `args`. A guest runner must enforce execution and memory limits. The catalog itself runs no package code. An absent dispatcher, error, embedded NUL or oversized result makes this candidate unavailable.

`Catalog::diagnostics` reports unresolved targets and mismatched definitions. `Catalog::warnings` records bounded runtime lookup errors. `Catalog::exports` returns native entries with grammatical variants, effective source and owner key. `loca::read`, `loca::write`, `xml::read` and `xml::write` operate on complete resources and preserve entry order.

Run `cargo test --locked -p gatekit-i18n` in GateKit. To compile a standalone consumer against the SDK with `rustc`, run `cargo test --locked -p gatekit-i18n --test bindings -- --include-ignored`. This also checks that mistyped calls fail to compile.

Compare keys, parameter names, literal values and rendered samples across source and packaged catalogs.
