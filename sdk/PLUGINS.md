# Plug-in contracts

[SDK](README.md) · [Build a mod](PROJECTS.md) · [InAPI extensions](EXTENSIONS.md)

## ABI 2

Export an undecorated `GateKitPluginInit` using the Windows x64 C calling
convention. Follow [gatekit.h](include/gatekit.h) and the [Rust SDK](rust/lib.rs).
Check table size before field access. Reject incompatible major versions.
Keep exceptions, panics and Rust-owned objects inside your boundary.
Host cannot recover from a native memory fault.

| Lifetime | Rules |
| --- | --- |
| Process | Host owns the immutable API table. Keep the context opaque. Never free Host memory. Stop calling services on initialization failure or completed shutdown. |
| Call | Borrow inputs only until return. Use unterminated UTF-8 text and paths. Log up to 8192 bytes per message. Probe reads with zero capacity, handle `SIZE_MAX` as unavailable, then read into your buffer and check the length. See the header for storage write results. |
| Profile | Enumerate resources from zero in profile content order. Keep `PACKAGE_ROOT` read-only. Use [Storage](WORLD.md#storage-examples) for personal settings. Never infer the profile from the working directory. |

1. **Initialize** on the client event thread in dependency order. Return zero
   to commit. On failure clean up before returning nonzero. Host cancels
   subscriptions and excludes dependents.
2. **Subscribe** to persistent events including `SHUTDOWN` in your initializer.
   Registration in a generation-zero event also lasts until replacement,
   cancellation or shutdown. World events and in-world key presses create
   subscriptions that expire on `WORLD_LEAVE`.
3. **Handle events** in dependency order. Host releases subscription and
   storage locks before each callback. Borrow events only until return.
   Change subscriptions from your initializer or event-thread callback.
   Each package has one handler per event. Replacement or cancellation
   (null callback) takes effect on the next delivery.
4. **Check readiness.** Successful activation emits `READY`. With `CAN_INPUT`,
   `KEY_DOWN` excludes repeats and packs the SDL keycode in the low 32 bits
   and modifiers in the high 32. Schedule UI changes on the game UI thread.
5. **Shut down** in reverse order on normal SDL exit or startup cancellation.
   Registration or startup failure can trigger `SHUTDOWN` before `READY`.
   Host defers delivery until binding transitions and cleanup attempts finish.
   Worker completion needs another event-thread entry. Release only unreachable
   resources. A shutdown notification cannot prove binding removal or engine
   completion. Exit can preempt the last callback. Restart to replace a DLL.

From an x64 MSVC developer prompt run
`cargo test --locked --offline -p gatekit-sdk --test abi -- --include-ignored`.
The [ABI tests](rust/tests/abi.rs) compare constants, fields and callback
signatures, parse C17 and C++20 syntax and compare MSVC sizes and offsets
with Rust. The package validator checks the plugin export separately.

## Typed services

Only a native entry can export a provider-initiated batch service. Native
and Wasm consumers can import it. For caller-initiated reads and changes
use [InAPI extensions](EXTENSIONS.md).

1. Declare the package-qualified ID, generation, side and Host delivery phase
   once in [lamp.rs](examples/first/lamp.rs). Change generation for incompatible
   layouts, semantics, units, authority or phase. The provider defines response
   semantics. Compatible releases can keep their generation.
2. `service!` creates fixed records and checked little-endian codecs without
   padding for `u8`, `i16`, `i32`, `u32`, `i64`, `u64`, finite `f32` and fixed
   arrays. Share the declaration. The [build script](examples/first/build.rs)
   writes `service.h`, `service.md` and `exports.toml` under Cargo's `OUT_DIR`.
   Use a separate directory per service.
3. [First Light](examples/first/lib.rs) passes `export_service!(lamp)` to
   `provide`. [Observer](examples/second/lib.rs) passes
   `import_service!(lamp, "Startup brightness")` and `handler!` to `respond`.
   These require `Exported` and `Imported` respectively. Reserve `lamp::SERVICE`
   for record generation and queries such as `revision`. Handle missing
   imports explicitly with `import_service!(optional lamp, "Startup brightness")`.
4. `submit!` copies up to 16 batches per provider per drain in the declared
   phase. Host invokes responders after the callback returns. Failed replies
   contribute no records. Each request or combined response allows 64 KiB.
   Call `results!` with the ticket in `RESOLVED.value` before that callback returns.

Used references embed metadata in the DLL's read-only `.gkops` section.
The package reader merges it with explicit manifest references. Inspect
dependencies without loading the DLL with
`gatekit -p NAME --json packages operations gatekit/first/lamp.adjust`.

## Rust guests

Use a [session task](WORLD.md#use-input-from-wasm-at-startup) for input
from startup or a [world task](WORLD.md#run-a-wasm-task-on-world-entry)
for character access. For synchronous batches use a handler.

[Lamp Guest](examples/guest/lib.rs) imports the same declaration as Observer.
Install `wasm32-unknown-unknown` for the pinned toolchain. From the
extracted SDK root run

```text
cargo build --manifest-path sdk/examples/guest/Cargo.toml --target wasm32-unknown-unknown --release --locked --offline
```

1. Create `sdk/examples/guest/package`. Copy
   `wasm32-unknown-unknown/release/lamp_guest.wasm` from the Cargo target
   directory into that folder as `GateKit_LampGuest.wasm`.
2. Run `gatekit --project sdk/examples/guest/gatekit.toml package` and
   enable the GKM alongside [First Light](PROJECTS.md#first-build).
3. Look for `Suggested brightness 0.25` in First Light's log. If Observer
   is active, First Light also logs its suggestion of 0.75.

Build a Rust `cdylib` with `wasm_guest!()` and a typed handler for each operation. Use `wasm_handler!(lamp, dim)` for a required operation or `wasm_handler!(optional lamp, "Startup brightness", dim)` for an optional feature. The validator reads the operation, generation and optional feature directly from the compiled exports. Guests have no WASI or other imports.

Host gives each batch handler a separate instance with a 64 KiB scratch
region. Instances divide the module's 4 MiB linear memory and 4,096 table
elements equally. Each can have one table. The initial allocation,
including the Rust stack, must fit its share. Wasmi checks growth and
allows one million fuel units per invocation.

A trap or a reply of the wrong size discards the handler's batch and
retires that handler for this generation. Other handlers keep their state.
Native providers can check `Client::revision` before using cached work.

For a `fit` operation, `Client::transform` decodes one batch per contributor in delivery order. If a correctly sized batch contains an invalid record, the SDK discards that contributor's entire batch for this call. The handler stays active. An empty reply set yields an empty vector. If every batch fails decoding or the batch boundaries are ambiguous, the call returns `None`.

For native `fit`, register `client.respond(service, gatekit_sdk::replaceable_handler!(placement, adjust))` during initialization. The macro declares a synchronous, stateless function with the service's record layout. Host checks that declaration against the registered operation before activation. Return a complete response for every input, including explicit no-change values. A callback error discards that contributor's whole batch. Keep the function bounded, avoid I/O and never call another transform from it. Native code runs in the game process and has no Wasm execution budget or fault isolation.

## Engine providers

Declare `engine_provider = true`, specific game builds and a native client entry. [Binding declarations](rust/bindings.rs) describe the physical range, representation and lifetime. Use `Binding::module` with a verified image digest and offset. For a component, use the canonical storage identity, world and instance generation. Advance the generation when storage is reused. Keep game pointers private.

During initialization call `replace_bindings(0, &claims)` with all initial claims. Retain the returned revision for the next replacement at a quiescent boundary. Supply the complete next set each time. Identical compatible observations can share one adapter. Exclusive or overlapping incompatible claims fail. Only the selected adapter can call `notify`. Host delivers the copied identity to observers after the original callback. A retired generation loses queued observations.

Handle ATTACH, VERIFY, DETACH and VERIFY_GONE. Check ownership even
during startup rollback. Never overwrite a successor. Report REJECTED
only for a clean refusal that leaves the previous configuration valid.
VERIFY_GONE requires verified restoration or confirmed expiry of the
original instance. Report UNCERTAIN if cleanup cannot be verified.
UNCERTAIN requires a restart before further changes to the registry.

Use [Binding Check](examples/binding-check/README.md) with the Host tests for shared observers, conflicting claims and adapter transfer on a synthetic component.

### When one request spans several callbacks

Suppose a UI adapter accepts request 7, returns and later receives a
reply. The request is still active between callbacks. If exit starts in
that gap, refuse request 8 while preserving the reply route and state
for request 7. A late reply can finish 7 once. Ignore duplicates.
Never wait on the game, UI or render thread.

If the adapter cannot finish or confirm cancellation before removal,
declare every required module entry with `Binding::retain_on_exit()`.
This implies exclusive access. Hosts without the option
reject the declaration. Startup rollback and live removal still use
DETACH and VERIFY_GONE. Only final shutdown sends CLOSE_ON_EXIT to
these entries. Close admission across the group on the first call,
serialized with admission and READY. Check each entry as Host visits it.

| CLOSE_ON_EXIT result | Adapter guarantee | Host check |
| --- | --- | --- |
| RETAINED | Admission is closed. The adapter owns the installed entry and preserves the code, data and resources for accepted work through process exit. | VERIFY returns OK. |
| OK | The adapter removed its entry. If exit preceded READY, prevent activation and follow this path. | VERIFY_GONE returns OK. |
| Any other response or failed check | Cleanup is unconfirmed. | Report failure without retrying removal. |

Host cannot inspect private work or guarantee completion before exit.
Keep late callbacks independent of Host services, other sources being
removed and resources released by SHUTDOWN. Retention grants no permission
to unload, replace or register the entry again.

For a live replacement, recheck the request and generation on a late
reply. Never pass old work to the replacement or retry an action whose
outcome is unknown. A mapped DLL alone preserves neither the entry
route nor the request state. If safe retirement cannot be established,
stop replacing and restart the game. See [Open a world container](WORLD.md#open-a-world-container)
for the distinction between cancelling a wait and undoing an action.

### Writing dynamic component fields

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

## Observe a shared UI

Native engine providers register
`client.provide(gatekit_sdk::export_service!(gatekit_sdk::ui::observe))`.

1. In an existing safe UI callback, use [ui::requested](rust/ui.rs) with
   the previous request number, initially zero. It checks developer access.
   Without a new request leave the UI untouched.
2. Copy up to 256 controls in one traversal. Assign unique nonzero IDs
   within the sample and a parent ID, zero for roots. Preserve IDs for
   matching controls across samples. Names can repeat and indices can
   shift. Assign a new ID when identity is uncertain.
3. Use `ui::observe::Control::new` with a nonempty role (up to 32 UTF-8
   bytes), a key (up to 96 bytes) and independently observed visibility.
   Exclude control characters, game pointers and user-entered text.
4. Call `ui::publish` with the complete batch or one
   `ui::observe::Control::missing(sample)` when unavailable. Record the
   request number even if queue admission fails.

Consumers must check the provider, generation and sample. Shared samples
cannot designate a local player, select an input mode or invoke an action.

## Replacing Rust guests

Keep the installed package unchanged. In a development session stage a complete package under `GateKit/Player/Reload/<publisher>/<package>/` in the selected profile. For Lamp Guest use `GateKit/Player/Reload/gatekit/lamp-guest/`. Keep the identity, entry path, schema, dependencies, operation contracts, static assets and other metadata unchanged. A new version must satisfy all active dependents.

Host verifies a snapshot of the staged files and prepares fresh instances off the event thread. At publication a busy handler, stale revision or failed preparation leaves the previous set active. A successful batch replaces every selected generation together. Instance globals start fresh. Restarting uses the installed packages again.

For an InAPI provider keep the complete service schemas unchanged,
including field names, types, examples and linked queries. An equal byte
count does not establish compatibility. Stage the rebuilt GKM as the
only file in the package's reload directory. If staging a loose package,
regenerate or omit `index.cbor` after changing the entry. A stale index
fails validation before the guest can be prepared.

For translations, stage a complete copy under `GateKit/Player/ReloadCatalog/<publisher>/<package>/` and edit only the catalogs. Successful publication triggers `CATALOG_CHANGED`.

### Reload a group of resource edits

In a `--develop` session, place the rebuilt data-only GKM by itself in
`GateKit/Player/Reload/<publisher>/<package>/` inside the selected profile.
The equivalent complete staging folder with `manifest.toml` and `index.cbor`
also works. Keep the manifest, variant, schemas, requirements and physical
assets unchanged. Use the developer command `reload` with a package ID for
one edit. Omit the ID to publish all staged data and Rust guests together.
Restart for native resources, changes to Prepare inputs or generator owners.

Subscribe to `RESOURCES_CHANGED` during initialization and call
`Client::resolved` at `READY`. During `RESOURCE_PREPARE`, read the proposed
records, validate a private candidate and call `Client::acknowledge_resources`
before returning. Every changed schema needs a reader. A rejected preparation
leaves the previous generation active. Discard the candidate on
`RESOURCE_ABORT`. Publish the candidate on `RESOURCE_COMMIT` and acknowledge
again after the swap. Match both notifications by generation. The
[resource client](rust/resources.rs) rejects late or duplicate receipts.

The worker releases staging handles after verification. A successful receipt
confirms the consumer swap. Existing readers can finish with the old data,
and engine effects have separate completion signals. If a commit receipt is
missing, Host reports the published revision and the unconfirmed consumer.
Reload the same group to request a fresh confirmation. Restarting returns
to the installed packages.

### Replace a native responder

In a `--develop` session, a plugin can replace a stateless handler while keeping its registrations and other handlers active. Declare exactly one replaceable handler in the installed package with `replaceable_handler!(lamp, adjust)`. Build the candidate as a separate Rust cdylib with `native_responder!(lamp, adjust)` and the same service declaration. The [descriptor](rust/exchange/unit.rs) includes the operation, generation, phase, ABI and both record layouts.

Stage the file as `GateKit/Player/Reload/<publisher>/<package>/<sha256>.dll` in the selected profile. Use the lowercase SHA-256 of the finished DLL. Send `reloadResponder` through the developer console with the package ID and digest. Check the matching commit receipt and a new response before relying on the edit. Use `installed` in place of the digest to restore the original handler. Each distinct loaded image stays mapped until process exit.

Host rejects a swap while the responder is executing. Keep the handler
synchronous and pure. The installed plugin owns tasks and registrations.
Each file is limited to 32 MiB. The process can retain up to 32 distinct
responder images totalling at most 128 MiB by PE image size. A loaded
image counts even if its entry point is missing.

## Localization

Declare `locales = "Locales"` under `[package.resources]` as in
[Arcana](examples/resources/gatekit.toml). Its [English contract](examples/resources/package/Locales/en.json)
defines a native handle and a named template. Compare the bundled Russian
translation with [another package's override](examples/overrides/package/Locales/ru.json).
These catalog examples need no DLL.

Use `mod.title` and `mod.description` for both the package card and the
in-game UI. Manager follows the application language. The runtime follows
the game language. Keep translation keys in setting descriptors for group
titles, choice labels and help text. Resolve them when the UI opens.

See `sdk/Localization.md` in the extracted SDK for the translator walkthrough,
15 game language tags, plural rules, grammatical variants and XML or LOCA
export. Tools includes `gatekit-i18n.exe`.

```rust
use gatekit_sdk::Client;

fn labels(client: Client) -> Option<(String, String)> {
    let title = client.i18n("mod.title")?;
    let status = client.format("spells.learned", &[("character", "Tav".into()), ("spell", "Fireball".into())])?;
    Some((title, status))
}
```

Local keys use dotted paths. Cross-package keys include the owner ID, as in `gatekit/arcana/mod.title`. To try a [translation-only package](examples/translation/gatekit.toml), enable it after the [sample spell list](examples/resources/gatekit.toml) and select Russian. Compare `mod.title` and `spells.title` with the original catalog. Other keys keep their original definitions.

To generate Rust accessors with Tools, run `gatekit-i18n bindings gatekit/arcana=sdk/examples/resources/package/Locales --output messages.rs`. Import `messages::Messages` and call `client.text_spells_learned("Tav", "Fireball")`.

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

## Native capture

The optional [gatekit-capture](capture/lib.rs) Rust crate links into the
consumer. It adds no Host imports. Use `surface::Format` for the declared
format and color space of a single presentation surface. Use `convert` only
for a private copy of red-first HDR10 pixels. It preserves alpha and row
padding. Linear window captures use `encode_linear` after white normalization.

The Windows x64 `scene` feature checks the active scene and compositor
for a temporary BG3 capture on the reference Steam build. Call it only inside
the verified renderer command after matching the executable digest. The
caller owns device, resource, generation, request and destination checks.
An absent signal leaves the transfer unknown. Never apply this scene check
to the full window. The `fixtures` feature is for tests only.
