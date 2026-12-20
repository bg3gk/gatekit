# GateKit SDK for Windows x64

This kit targets GateKit ABI 2. The current engine providers target BG3 build 27290467. Native libraries run in the game process. A faulty library can crash the game.

## Native projects

Run `gatekit init` in an empty folder. Edit `package/manifest.toml` for the mod identity and DLL name. Keep the Cargo package name in sync with `gatekit.toml`. Commit both manifests, the toolchain pin and Cargo.lock. Exclude `.gatekit`, `target` and `dist`.

```toml
[build]
sdk = "0.1.0-alpha.1"
package = "my_plugin"
```

The SDK pin selects a GateKit release. The ABI version is independent. Optional `features` lists single diagnostic Cargo features accepted by `gatekit package --feature NAME`. Optional `files` lists the exact relative files under `package/`, including the manifest. GateKit adds the DLL and a root LICENSE if present. An empty list accepts all regular files. Run `gatekit package` to build and check the release ZIP in `dist/`.

## First build

Install the Rust toolchain pinned in the extracted SDK's `rust-toolchain.toml`. The extracted root contains the Cargo workspace, validator, and toolchain file. This guide lives under `sdk/`. Use `sdk/rust` for the mod dependency. Author tools can also use `crates/binary` for image inspection and `crates/i18n` for catalog validation. Fetch pinned dependencies once with `cargo fetch --locked` if the local Cargo cache is empty. From the extracted root run

```text
cargo build --workspace --release --locked --offline
cargo test --locked --offline -p gatekit-sdk
```

Create these folders outside the SDK. Source paths below are relative to this guide. Build outputs under `target` are relative to the workspace root. The Rust SDK provides `valid_package_id` for permanent IDs and `package_name` for suggested filenames.

| Destination | Files |
| --- | --- |
| `GateKit_First` | `examples/first/manifest.toml` and `target/release/first.dll` renamed to `GateKit_First.dll` |
| `GateKit_Second` | `examples/second/manifest.toml` and `target/release/second.dll` renamed to `GateKit_Second.dll` |
| `GateKit_Arcana` | Contents of [examples/resources](examples/resources), including `Locales` and `Changes.toml` |
| `GateKit_Palette` | Contents of [examples/data](examples/data) |

Run `gatekit-validate.exe GateKit_First` and review the inferred operations and SHA-256. To produce a new archive use `gatekit-validate.exe --pack GateKit_First GateKit_First-1.0.0.zip`. The validator accepts folders and ZIPs without executing the entry. Its digest identifies the unpacked inventory. Calculate a separate checksum for the ZIP.

Copy the folders into the selected profile's `GateKitMods` and enable each in Manager. Start the profile from Manager or run `gatekit -p NAME run`. The two native examples exchange a brightness suggestion. Check `GateKit/Player/Mods/gatekit/first/plugin.log` for `Suggested brightness 0.75`. Close the game before removing installed packages. Use `gatekit -p NAME packages remove ID --confirm` for managed imports.

To start a native mod, copy [template](template) outside the SDK, change the Cargo package name, entry filename, identity and metadata, and point the dependency at this SDK's `rust` directory. Copy `rust-toolchain.toml` into your project. Run `cargo generate-lockfile --offline` once and keep the resulting lockfile. Build a cdylib with `cargo build --release --locked --offline`. Ship only your manifest, compiled entry, required resources and notices. Use `Publisher_PackageName-<version>.zip` with one `Publisher_PackageName/` folder. See PACKAGES.md for dependency ordering, optional `load_before` and `load_after` hints, profile rules, resource paths and updates.

## ABI 2

The complete declarations are in [gatekit.h](include/gatekit.h) and [the Rust SDK](rust/lib.rs). Export `GateKitPluginInit` with the Windows x64 C calling convention and an undecorated name. Check the table size before reading fields and reject incompatible major versions. A zero return commits initialization. Any other value cancels subscriptions and excludes dependents. Initialize on the client event thread. No exceptions, panics or Rust-owned objects may cross the boundary. The host cannot recover from a native memory fault.

The [ABI tests](rust/tests/abi.rs) compare the header's constants, record fields and callback signatures with Rust. From an x64 MSVC developer prompt, run `cargo test --locked --offline -p gatekit-sdk --test abi -- --include-ignored` to include the compiler check. It parses the shipped header in C17 and C++20 syntax-only modes and compares MSVC's reported sizes and field offsets with Rust layouts. The package validator separately checks the native plugin export.

The host owns the immutable API table for the process lifetime. Keep the context opaque. Stop using services when initialization fails or shutdown completes. Never free host memory. All input bytes are borrowed only for a call. Text and paths use UTF-8 without a terminator. Logging accepts up to 8192 bytes per message. A read with zero capacity returns the required byte count, SIZE_MAX means unavailable. Supply caller-owned storage and check the returned length. Writes return zero only on success. Resource enumeration starts at index zero and follows profile content order. Initialization and normal event delivery follow dependency order. PACKAGE_ROOT is read-only. PROFILE_ROOT is the only location for local settings. Never infer a profile from the current working directory.

Register and cancel callbacks from your own initializer or a callback on the event thread. One subscription per package and event is active at a time. Registering again replaces it. A null callback cancels it. Changes take effect on the next delivery and leave other packages untouched. Registration during initialization or a generation-zero event lasts until replacement, cancellation or shutdown. Registration during a world event or in-world key press expires on WORLD_LEAVE. Register persistent world handlers in the initializer. Borrow events only until the callback returns. The host releases subscription and storage locks before calling a plugin.

READY follows successful activation. With CAN_INPUT, KEY_DOWN carries the SDL keycode in the low 32 bits and modifiers in the high 32 bits and excludes repeat events. Schedule UI changes on the game UI thread.

Subscribe to SHUTDOWN during initialization to release package resources. A successful native initializer can receive SHUTDOWN before READY if registration or startup fails. Host rolls back bindings first. On normal SDL shutdown and on startup cancellation, Host shuts down active packages in reverse order. An initializer returning a nonzero status must release its own resources before returning. Do not assume a callback after a crash. Replacing a whole native plugin requires a restart.

## Typed services

Keep private calculations in ordinary Rust functions. To share an operation, define it once as in [lamp.rs](examples/first/lamp.rs). Give it a package-qualified ID, a contract generation, side and delivery phase. Change the generation for incompatible layouts or semantics, including units, authority and phase. A compatible package release can keep its generation.

Only a native entry can export an operation using `Client::provide`. Native and Wasm entries can import operations. The provider chooses a supported Host delivery phase and owns the meaning of each response.

1. `service!` creates fixed request and response records and checked codecs. Wire values use little-endian order without padding. The fields support `u8`, `i32`, `u32`, `i64`, `u64`, finite `f32` and fixed arrays of those types.
2. [First Light's build script](examples/first/build.rs) writes `service.h`, `service.md` and `exports.toml` to Cargo's `OUT_DIR`. Give each service its own output directory. Share the Rust declaration with both native and Wasm consumers.
3. [First Light](examples/first/lib.rs) registers `export_service!(lamp)` using `provide`. [Observer](examples/second/lib.rs) registers `import_service!(lamp, "Startup brightness")` using `respond` and `handler!`. Used references embed metadata in the DLL's read-only `.gkops` section. The package reader merges this with any explicit manifest references. No separate manifest edit is needed for a generated reference.
4. `submit!` queues a copied batch during the declared phase. Host calls responders after the submitting callback returns. Use `results!` with the ticket in `RESOLVED`'s `value` during that callback. A failed response contributes no records. Tickets expire when the callback returns. A request or combined response is limited to 64 KiB. Each provider can queue 16 batches per drain.

`Client::provide` takes an `Exported` registration and `Client::respond` takes an `Imported` registration. The compiler rejects a bare `lamp::SERVICE` or a reference in the wrong direction. Keep using the service description for record generation and queries such as `revision`.

Use `import_service!(optional lamp, "Startup brightness")` for a feature that can be absent. Account for that absence in the mod. Inspect dependencies without loading the DLL using `gatekit -p NAME --json packages operations gatekit/first/lamp.adjust`.

### Rust guests

The standalone [Lamp Guest](examples/guest/lib.rs) imports the same declaration as Observer. Install the `wasm32-unknown-unknown` target for the pinned Rust toolchain. In the extracted SDK run

```text
cargo build --manifest-path sdk/examples/guest/Cargo.toml --target wasm32-unknown-unknown --release --locked --offline
```

Copy `examples/guest/manifest.toml` and `examples/guest/target/wasm32-unknown-unknown/release/lamp_guest.wasm` into `GateKit_LampGuest`. Rename the binary to `GateKit_LampGuest.wasm`. If you set `CARGO_TARGET_DIR`, use that output directory. Verify the folder and enable the package alongside First Light. Its log should include the guest's suggestion of 0.25. If Observer is active, First Light also receives its suggestion of 0.75.

Build a Rust `cdylib` with `wasm_guest!()` and a typed handler for each operation. Use `wasm_handler!(lamp, dim)` for a required operation or `wasm_handler!(optional lamp, "Startup brightness", dim)` for an optional feature. The validator reads the operation, generation and optional feature directly from the compiled exports. Guests have no WASI or other imports.

Host gives each handler a separate instance and a 64 KiB scratch region. It divides each module's 4 MiB linear memory and 4,096 table elements equally among handlers. Each instance can have one table. Initial allocations must fit its share, including the Rust stack. Wasmi checks growth and allows one million fuel units per batch. A trap or a reply of the wrong size discards the handler's batch and retires the handler for this generation. Other handlers keep their state. Providers can check `Client::revision` before using cached work.

For a `fit` operation, `Client::transform` decodes one batch per contributor in delivery order. If a correctly sized batch contains an invalid record, the SDK discards that contributor's entire batch for this call. The handler stays active. An empty reply set yields an empty vector. If every batch fails decoding or the batch boundaries are ambiguous, the call returns `None`.

For native `fit`, register `client.respond(service, gatekit_sdk::replaceable_handler!(placement, adjust))` during initialization. The macro declares a synchronous, stateless function with the service's record layout. Host checks that declaration against the registered operation before activation. Return a complete response for every input, including explicit no-change values. A callback error discards that contributor's whole batch. Keep the function bounded, avoid I/O and never call another transform from it. Native code runs in the game process and has no Wasm execution budget or fault isolation.

### Engine providers

Declare `engine_provider = true`, specific game builds and a native client entry. [Binding declarations](rust/bindings.rs) describe the physical range, representation and lifetime. Use `Binding::module` with a verified image digest and offset. For a component, use the canonical storage identity, world and instance generation. Advance the generation when storage is reused. Keep game pointers private.

During initialization call `replace_bindings(0, &claims)` with all initial claims. Retain the returned revision for the next replacement at a quiescent boundary. Supply the complete next set each time. Identical compatible observations can share one adapter. Exclusive or overlapping incompatible claims fail. Only the selected adapter can call `notify`. Host delivers the copied identity to observers after the original callback. A retired generation loses queued observations.

Handle ATTACH, VERIFY, DETACH and VERIFY_GONE. Verify ownership before restoring anything and never overwrite a successor. Report REJECTED after a clean refusal. If restoration cannot be verified, report UNCERTAIN. The affected registry requires a restart.

Use [Binding Check](examples/binding-check/README.md) with the Host tests for shared observers, conflicting claims and adapter transfer on a synthetic component.

#### Writing dynamic component fields

Use the [native fields API](rust/fields.rs) for exclusive writes inside a
managed component callback. Verify the live adapter, then call
`client.enter_binding(key, revision, phase, epoch)` and hold the returned
guard on that thread until the handler returns. A module binding or a
secondary observer cannot enter this scope. A refused entry must skip
writes and preserve any outstanding restoration until a valid phase.
If shutdown interrupts the callback, discard late results. Allow in-flight
calls to finish and drop existing guards and leases without starting any
new work. A phase guard always leaves on the entering thread. After
revocation this only clears local bookkeeping. A late release of a revoked
lease has no effect on game objects or a subsequent owner's reservation.

Submit a `FieldSet` to `client.claim_fields`. Agree on the lowercase ASCII
family name, salted entity ID, subkey and byte offsets with other providers
of that resource. The family is 1–128 bytes and may also use digits, dots,
underscores and hyphens. The subkey distinguishes slots within the same
entity. Use `client.field_storage(family, entity, subkey)` for the matching
`Binding::component` storage ID in this session. Neither package names nor
local model tokens separate overlapping ranges.

A set contains 1–8 disjoint ranges and 1–8 allowed key and phase pairs,
including the current callback. All callbacks must be active in the same
world. A conflict in any range rejects the complete set. Hold the lease
through restoration and keep a copy of its token with any queued work.
Before applying or restoring, verify the engine object, its generation
and the current value, then check `client.fields_current(token, instance)`.
An unchanged address alone cannot establish ownership.

Replacing any referenced callback invalidates the entire lease. Unrelated
registration changes preserve it. Dropping the lease releases all ranges
and invalidates outstanding tokens. Host never writes a saved value back
on behalf of a provider. Native providers must coordinate updates at a
quiescent boundary and handle external edits independently.

For [equipment visibility](rust/equipment.rs), the provider supplies one observation per slot. A resolution carries a choice and an opaque receipt. Drawn items stay under game control. Report the attempted application and a separate read through `gatekit/equipment.receipt` for each nonzero receipt. A slot read alone cannot establish what appeared on screen.

An observation batch may be partial. When a slot disappears or the provider stops observing a view, send `Withdrawal::from(&previous)` through `gatekit/equipment.withdraw`. Keep the exact world, subject, item, generation, slot, view and camera until acknowledged. An old withdrawal cannot expire a replacement on the same slot.

### Observe a shared UI

Native engine providers can register `client.provide(gatekit_sdk::export_service!(gatekit_sdk::ui::observe))`. On an existing safe UI callback use [ui::requested](rust/ui.rs) with the last submitted sample number, initially zero. It checks developer access before querying the service revision. Without a new request leave the UI untouched. On a new request copy up to 256 controls from a single traversal. Give each a nonzero ID unique within that sample and a parent ID, using zero for a root. Call `ui::publish` with the complete batch or one `Control::missing(sample)` when unavailable. Record the requested sample number even if queue admission fails. A later request has a new number.

Send only bounded UTF-8 keys and roles with independently observed visibility. Game pointers and user-entered text stay out of the wire format. Shared samples identify the provider and instance. They cannot designate a local player, select an input mode or invoke an action.

For useful comparisons, preserve opaque IDs across neighboring observations of matching controls. Avoid traversal indices or page names as IDs. Insertion can change sibling indices and two controls can share the same name. Allocate a new serial when identity is uncertain. The client must still check the current provider, generation and sample before using a result.

## Replacing Rust guests

Keep the installed package unchanged. In a development session stage a complete package under `GateKit/Player/Reload/<publisher>/<package>/` in the selected profile. For Lamp Guest use `GateKit/Player/Reload/gatekit/lamp-guest/`. Keep the identity, entry path, schema, dependencies, operation contracts, static assets and other metadata unchanged. A new version must satisfy all active dependents.

Host verifies a snapshot of the staged files and prepares fresh instances off the event thread. At publication a busy handler, stale revision or failed preparation leaves the previous set active. A successful batch replaces every selected generation together. Instance globals start fresh. Restarting uses the installed packages again.

For translations, stage a complete copy under `GateKit/Player/ReloadCatalog/<publisher>/<package>/` and edit only the catalogs. Successful publication triggers `CATALOG_CHANGED`.

### Replace a native responder

In a `--develop` session, a plugin can replace a stateless handler while keeping its registrations and other handlers active. Declare exactly one replaceable handler in the installed package with `replaceable_handler!(lamp, adjust)`. Build the candidate as a separate Rust cdylib with `native_responder!(lamp, adjust)` and the same service declaration. The [descriptor](rust/exchange/unit.rs) includes the operation, generation, phase, ABI and both record layouts.

Stage the file as `GateKit/Player/Reload/<publisher>/<package>/<sha256>.dll` in the selected profile. Use the lowercase SHA-256 of the finished DLL. Send `reloadResponder` through the developer console with the package ID and digest. Check the matching commit receipt and a new response before relying on the edit. Use `installed` in place of the digest to restore the original handler. Each distinct loaded image stays mapped until process exit.

## Localization

See `Localization.md` in the SDK for a translator walkthrough, the 15 game language tags, plural rules, grammatical variants and standalone XML or LOCA export. The `gatekit-i18n.exe` utility ships in Tools. Start with [Arcana](examples/resources/Locales/en.json) for a native handle and a named template, then inspect [the Russian override](examples/overrides/Locales/ru.json). The examples declare their data in `manifest.toml` and need no DLL.

Declare `locales = "Locales"` under `[resources]`. The [Arcana example](examples/resources) includes the English contract and a Russian translation. Use the literal strings `mod.title` and `mod.description` for both the package card and the in-game UI. Manager follows the application language. The runtime follows the active game language. Keep translation keys in setting descriptors, including group titles, choice labels and help text. Resolve them as the UI opens.

```rust
use gatekit_sdk::Client;

fn labels(client: Client) -> Option<(String, String)> {
    let title = client.i18n("mod.title")?;
    let status = client.format("spells.learned", &[("character", "Tav".into()), ("spell", "Fireball".into())])?;
    Some((title, status))
}
```

Local keys use dotted paths. Cross-package keys include the owner ID, as in `gatekit/arcana/mod.title`. To try a [translation-only package](examples/translation), enable it after the [sample spell list](examples/resources) and select Russian. Compare `mod.title` and `spells.title` with the original catalog. Other keys keep their original definitions.

To generate Rust accessors with Tools, run `gatekit-i18n bindings gatekit/arcana=sdk/examples/resources/Locales --output messages.rs`. Import `messages::Messages` and call `client.text_spells_learned("Tav", "Fireball")`.

Use `client.locale()` for the BCP 47 language tag and `client.handle(key)` for a key declared in the English `exports` table. `client.game_text(handle)` returns the available native text with its positional parameters intact. It checks the prepared profile output, including resolved native overrides, then the stock archives. An English-only override leaves an existing stock translation in the active language intact. The first query outside the prepared output indexes the stock archives once per process. Request stock strings during initialization. Late changes made by other runtimes can differ from the prepared result.

For grammatical variants, pass speaker and listener after the arguments with `client.format_variant` or after the handle with `client.game_variant`. Rust uses `Gender::Male`, `Gender::Female` and `Gender::Neutral`. The stock index uses the default form. Explicit variants are available from GateKit catalogs.

For grammar beyond ICU cardinal rules, declare `locale_formatters = "Grammar.wasm"` alongside `locales`. Register each catalog formatter with `wasm_formatter!("equipment.summary", summary)`. The [formatter API](rust/formatter.rs) accepts only the contributing definition's named arguments, language and grammatical pair. See `Localization.md` for a complete callback. Translation packs supply their own private module.

Use `client.handle("gatekit/arcana/spells.learned")` when authoring a native reference. A call to `game_text` with that handle returns the template. BG3's widget or Stats record must still provide the positional values.

### Native service

Check `GK_CAN_LOCALIZE` and the size of `GateKitApi` before calling `localize`. The catalog is ready during initialization. Subscribe there to `GK_CATALOG_CHANGED` to observe the committed initial snapshot before READY and subsequent successful replacements. Event value is the increasing catalog revision. Query again inside the callback and update mounted controls on the UI thread. The game language stays fixed during the process.

| Operation | Key | Parameters |
| --- | --- | --- |
| GK_LOCALE | Empty | None |
| GK_MESSAGE | Local or qualified key | Up to 64 distinct names |
| GK_HANDLE | Exported key | None |
| GK_GAME_TEXT | Native handle | None |

Combine GK_MESSAGE or GK_GAME_TEXT with a speaker flag and a listener flag using bitwise OR. Each omitted flag defaults to male. Set every `GateKitParameter.size` to the exact structure size. Supply a nonempty UTF-8 name. GK_TEXT uses the text pointer and length. GK_INTEGER uses signed 64-bit two's complement in `bits`, GK_NUMBER uses finite IEEE 754 binary64 bits and GK_BOOLEAN uses 0 or 1. Clear unused fields. Keys, names and individual text arguments accept up to 8192 bytes each.

The caller owns the result buffer. The return value is the required UTF-8 length in bytes with no terminator. An undersized buffer stays untouched. Retry with the required capacity and check the new length. SIZE_MAX means invalid input or unavailable data. A missing message returns the path after exhausting fallback languages and emits a bounded diagnostic.

## World and storage events

The standalone [Play Clock](examples/play-clock/lib.rs) tracks real time in a loaded world, including pauses. Each save carries its own total. Reloading an older save resumes that branch's clock. The example reads the package section once on entry and computes each new total from the same start time. It reports a saved total in its log only after a matching successful transaction. An unavailable snapshot or an unknown payload is left untouched.

From the extracted SDK, run

```text
cargo test --manifest-path sdk/examples/play-clock/Cargo.toml --locked --offline
cargo build --manifest-path sdk/examples/play-clock/Cargo.toml --release --locked --offline
```

Copy `examples/play-clock/manifest.toml` and `examples/play-clock/target/release/play_clock.dll` to a new folder named `GateKit_PlayClock`. Rename the DLL to `GateKit_PlayClock.dll`. If you set `CARGO_TARGET_DIR`, use its `release` folder for the binary. Validate and install the package. Load a verified save in an isolated profile, make two new saves and reload the first one. Compare the times in the package log. The example uses eight little-endian bytes for milliseconds and treats an empty section as zero.

**Check capabilities before subscribing.** SDL supplies CAN_INPUT and CAN_LOCALIZE. The local world provider adds CAN_WORLD on the qualified Steam 27290467 DX11 and Vulkan images. It issues events on the SDL event thread when the client and local server agree. A missing server does not identify a guest. Check CAMPAIGN separately for a verified identity. Treat world generations as session-local tokens independent of equipment observation IDs.

On the supported Steam images the local provider offers CAN_SAVE when it can observe the save protocol in an isolated profile. This capability permits subscription. Check SNAPSHOT and CAMPAIGN on WORLD_ENTER to learn whether the selected revision is available. The Host verifies an existing load against its archive and keeps package sections in the selected Player state. Saves, loads and world changes can fail independently. Treat unavailable data as temporary. Never write a fallback file beside an LSV. The BG3 provider leaves CAN_GUEST unavailable. An in-memory provider tests the guest contract with two independent native SDK consumers.

Frames or equipment updates can arrive while Host verifies a load. Keep choices temporary until WORLD_ENTER, then replace them with the preferences for the newly confirmed campaign. Use WORLD_LEAVE to clear the active generation. A second local player can share the same world and save authority. The number of users does not identify a network guest.

| Capability | Event or service | Contract |
| --- | --- | --- |
| CAN_WORLD | WORLD_ENTER | A new generation for every load, including a reload of the same slot. Value 1 means local or host and 2 means guest. Replace all previous actor preferences. |
| CAN_WORLD | WORLD_LEAVE | Discard stale UI commands and pending edits. The old storage context is already unavailable. |
| CAN_WORLD and CAN_RESEARCH | RESEARCH | Developer-only native callback addressed to this package in a running local world. The generation identifies the Host world. The value is a package-defined positive `u32` selector from the developer console's `run` command. Reject unknown selectors. |
| CAN_WORLD and CAN_SAVE | SNAPSHOT | Read this package's selected slot data. An empty buffer means no prior value. An unavailable result may indicate a foreign schema. Leave that section intact. |
| CAN_WORLD and CAN_SAVE | BEFORE_SAVE | Value is the transaction ID. Write only from this callback with the event's generation. Record your revision only if the write succeeds. Omitting a write retains the previous section. An empty write clears it on success. |
| CAN_WORLD and CAN_SAVE | AFTER_SAVE | Value is the matching transaction ID after successful engine confirmation or zero after failure or cancellation. Clear a pending edit only if the acknowledged revision is still current. |
| CAN_WORLD and CAN_GUEST | GUEST | Preferences stay local. Check CAMPAIGN for a verified UUID. With no verified ID, guest writes last only for this generation. A failed write leaves the previous value intact. |

For CAMPAIGN, SNAPSHOT and GUEST reads use an empty name and index zero. Each snapshot or guest value is limited to 256 KiB. Use the active world generation for writes. To explicitly clear the entire local guest cache for this package, pass GUEST, generation zero and an empty buffer. Each package's guest cache uses at most 2 MiB per profile, including its metadata. Older campaigns are evicted in least-recently-used order.

Host-role packages require a confirmed game host.
