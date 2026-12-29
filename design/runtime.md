# Host and SDK contracts

These requirements govern execution inside BG3. See the [architecture](architecture.md)
for process boundaries and the [SDK](../sdk/README.md) for supported calls.

## Runtime and SDK

A Rust operation is a query, event or effect. Specify side, phase, identity,
units and failures for every caller, from the console to a published mod.
An internal function needs no operation ID.

### Registration lifetime

Host owns registration lifetimes, even after a guest trap. Keep a subscription
for the activation or a shorter scope. Dropping it requests cancellation.
Drain in-flight calls before releasing code. Revalidate weak handles when
deferred work completes.

Track an accepted native request across gaps between callbacks. Close
admission for the entire operation before breaking any dependency.
At final exit distinguish verified removal, [confirmed retention](../sdk/PLUGINS.md#when-one-request-spans-several-callbacks)
through process exit and unknown cleanup. Retention proves neither request
completion nor safe unload. Startup rollback and [live replacement](evidence.md#replace-one-generation)
still require verified removal of retired entries.

### Share only what needs a boundary

| Audience | Author writes | Build supplies |
| --- | --- | --- |
| Same module or crate | Rust types, functions and tests | Normal Rust linkage |
| Another package | One service declaration in an importable Rust crate | Checked codecs, entry points, required and optional imports, documentation and diagnostics |
| Multiple implementations of the same game behavior | A shared contract whose meaning survives a different adapter | The same machinery under a common ID |

A mod defines what an operation means. GateKit delivers it during the
declared phase.
Authors can keep native bindings private or export pure computations.

Only identifiers, owned state and encoded data cross boundaries. Generate
owned records from [service declarations](../sdk/rust/services.rs) with the
[SDK generator](../sdk/rust/services/generate.rs). Keep macros small and
policy in functions to limit recompilation.

### Choose execution by cost and lifetime

| Target | Good fit | Boundary |
| --- | --- | --- |
| Rust → Wasm, Wasmi by default | Console expressions, reloadable rules, translations, stateful UI logic | Validated values, explicit host operations, isolated memory and bounded work |
| Native Rust | Engine callbacks, GPU work, large geometry jobs, direct low-level access | Same process as BG3. A fault can terminate the game. |
| External Rust | Compilation, indexing, heavy analysis, replay and packaging | Asynchronous session messages or offline files |

Target `wasm32-unknown-unknown` without ambient WASI, filesystem, network
or engine pointers. Compare activation cost, batch time, frame tails and
memory before switching engines.

- Give each guest generation its own store. Check signatures, memory, table and buffer limits at load and growth. Meter [fuel](https://docs.rs/wasmi/latest/wasmi/struct.Config.html#method.consume_fuel), host calls, queue depth and copied bytes independently. A trap discards pending outputs and isolates the faulty handler. Preserve committed state and unrelated services.
- Use ordinary Rust calls within a build. Across independently built native libraries use a small sized, versioned ABI with explicit calling convention, fixed representations, lengths, allocation owners and error returns. Generate declarations from Rust. Keep references, futures, closures, trait objects, destructors and unwinding on their originating side. See [Rust layout guarantees](https://doc.rust-lang.org/reference/type-layout.html).
- Preserve signed and unsigned 64-bit values exactly. Distinguish absence, unsupported data, partial observation and a valid empty result. Test adjacent identifiers above 2^53, integer extremes, malformed batches and stale handles.

### Dispatch

1. Resolve only used operations. `require` makes absence a dependency failure. Optional acquisition returns an availability result. Dynamic lookup gets a runtime check. Preserve the identity of the caller through service calls.
2. Install one implementation per operation and context. A missing or ambiguous implementation cannot receive calls. Stage subscriptions before activation. Reject synchronous cycles and invoke package code outside Host locks.
3. Borrow engine data only on its owning thread and phase. Deliver one immutable batch per compatible observation. A synchronous fit must finish in that phase. A deferred effect returns a ticket. Defer reentrant subscription changes until the next valid boundary.
4. [Resolve contributions](#composition-and-conflicts), recheck authority and generations, then submit. Dispatch never waits for a tool or worker that needs the game thread.

Change the contract generation when units, authority, order, phase, lifetime or completion semantics change even if the fields still match. A relocated function with equivalent verified behavior needs only a new binding. Package version, state schema, ABI, contract generation and executable identity evolve independently. Retire incompatible prototypes directly.

## Composition and conflicts

A player should be able to keep a dye, choose a helmet rule for dialogue and leave the rest of both mods active. Resolve the smallest disputed property. Preserve the input, contributors, decision, submission and observed outcome.

### Four independent decisions

| Question | Rule | Precedent |
| --- | --- | --- |
| Which packages start? | Resolve required dependencies before optional ordering hints. Reverse the order on shutdown. | [LOOT](https://loot.readthedocs.io/en/latest/app/sorting.html) |
| What reaches the private game view? | Apply ordered edits against identified inputs. Show the affected record and field. | [xEdit](https://tes5edit.github.io/docs/5-conflict-detection-and-resolution.html), [TweakXL](https://github.com/psiberx/cp2077-tweak-xl/wiki/YAML-Tweaks) |
| When can code act? | Share compatible event sources. Keep preparation, observation and mutation phases explicit. | [Fabric](https://docs.fabricmc.net/develop/events/), [Factorio](https://lua-api.factorio.com/latest/auxiliary/data-lifecycle.html) |
| What wins at runtime? | Use the property's composition rule. Ordering alone can leave the last writer in control. | [Harmony priorities](https://harmony.pardeike.net/articles/priorities.html) |

### Prepare content

**Build** reads unpacked projects from `Data`. Use type-defined directories,
explicit overrides and diagnostics for ambiguous matches. Separate asset
conversion from compression. A record has a type and stable human-readable
ID distinct from scoped native keys, labels and paths. Numeric indices
belong to a retained catalog generation. Only the type owner defines
its schema. Consumers declare the type and required contract. Allow
index inspection and lossless file extraction without a schema. Require
structured editable round trips with matching field and patch semantics
when the schema is available.

**Prepare** follows the [publication contract](physical-formats.md#resources-and-prepare).
Each generator reads resolved inputs. Compose by type, keeping provenance
down to individual operations. Later replacements win each field unless
a valid player choice overrides them. Show results in package and conflict
views.

**Runtime** adapters handle discovery, lookup and range reads for each
consumer. Track prepared, routed and adopted generations separately.
Stage related changes together and retain the previous generation on
failure. Support hot reload where verified. Otherwise report the required
reload boundary or an unknown outcome. Verify release before retirement.
Keep mutable state in [Storage](installation.md#persistence-and-authority).

Resolve aliases, selectors, anchors and linked records against one input revision. Use the [content resolver](../crates/game/src/content/changes.rs). `Set` replaces a field, `Add` deduplicates, `Append` can repeat, `Remove` removes matches. A relative insertion needs a unique anchor. Show when a later whole-record replacement discards an earlier field edit.

Two mods can extend the same spell list. Coalesce the same spell ID, retain distinct members and check linked choices and progression counts. Two different implementations of one spell need an explicit rule. Never infer equivalence from the display name. Generate a derived patch against the selected inputs where useful, as in [Synthesis](https://mutagen-modding.github.io/Synthesis/). Invalidate it on input changes. Preserve originals and report collisions in opaque formats.

### Protect physical resources

Host checks a static claim against the exact image, module, relative interval, representation and access. For a dynamic claim include storage identity, world, instance generation, field interval and allowed phase. Separate names do not separate overlapping bytes. Reuse of an address, entity or slot never transfers ownership.

Share equivalent observations through one sampling point. Refuse incompatible overlapping modifications before installation. Permit independent fields unless a joint invariant forbids it. Unregistered native activity remains unattributed. Moving a package in the load order cannot make conflicting native changes safe.

### Resolve meaning

Different sites can affect the same visible object. Group proposals by operation and the relevant world, actor, item, model, view, camera, property and phase. Evaluate every contributor on the same original snapshot.

| Intent | Resolution |
| --- | --- |
| Abstain or inherit | Leave the choice to other contributors and BG3. |
| Equal requests | Share one result and keep each owner's lifetime. |
| Opposing exclusive requests | Apply a matching profile rule or compatibility package. Otherwise retain or restore the verified baseline. |
| Numeric correction | Specify origin, frame, units, order, rounding and cumulative bounds. Reject an invalid correction in full. |
| Membership or veto | Deduplicate identical changes. Require a rule for add versus remove. Resolve authorized vetoes once. |

A shield offset changes the obstacle for a hand crossbow. Apply it before clearance. Two translations in a fixed frame may add. A rotation and a translation in a moving frame require a defined order. Refit from the original each time so ten retries of 5 mm still produce 5 mm.

For a [Combat Extender](https://github.com/Zehtukae/combat-extender/blob/4c864f0301ab030d65b34c110233f7f77258003a/CombatExtender/Mods/CombatExtender/ScriptExtender/Lua/BootstrapServer.lua#L1179-L1205) style armour rule, key the contribution by combat instance, participant and rule owner. Re-entry by the same participant must not stack a second bonus. A hot edit replaces the owned contribution. A different encounter gets a fresh lifetime. Check the visible Armour Class and its return to baseline, including a concurrent bonus from another owner.

The inspector can preview the same resolver on a copy. Save a preference for the affected packages, selector, property and rule revision in the selected profile. Revalidate after change. Removing a dialogue visibility override leaves independent placement and dye decisions intact.

### Outcomes and recovery

A ticket records acceptance. Track the decision, dispatch, acknowledgement and independent observation separately. Include participant generations, target revision, phase, binding revision and rule. A lost acknowledgement can mean the effect already happened. Suspend unsafe retries.

If a mod hides a helmet and BG3 subsequently writes the same value, comparing the Boolean cannot prove ownership. Release only the final applicable lease and only against the same instance, generation and expected revision. Preserve external changes. Report uncertain recovery.

Exercise [ownership](../crates/host/tests/ownership.rs) with aliases, opposite discovery orders, identical and conflicting requests, replacement objects, stale preferences, a refused commit and same-value external writes. Replaying recorded inputs must explain the original decision without loading a mod.

## Interaction and diagnostics

Share session identity, queries, actions and outcomes across [GPUI](https://gpui.rs/)
desktop and embedded views, console and external tools. Native game controls use
the same model through an adapter. BG3 owns its event loop and window.

Host bounds input to the game image. A worker prepares scenes independently of
game and presentation threads. Renderer adapters own swap chains, device resources
and synchronization and composite completed regions before presentation. Verify
queuing, presentation and visible pixels separately.

Keep the console open on focus loss but release input. Recompute bounds and
coordinates on resize. Expose the same model to code, reject stale edits and
separate editing from execution.

### UI and input

A mod can describe its settings in Rust and leave focus, device routing and presentation to the host. A custom surface can reuse the same actions. Compare [BG3 MCM](https://github.com/AtilioA/BG3-MCM/blob/main/wiki.md) for mod-owned settings and change events.

A [surface](../crates/host/UI.md) identifies its owner, local player, mode, generation, revision and authority. Publish stable keys, roles, text, bounds with units, supported actions and known visibility. Shared observations can lack a player or input authority. A dialogue answer in a view model can be hidden while speech continues.

Query by role and key. Reject ambiguous or disabled targets. Stage commands until the submission succeeds. Dispatch on the owning UI thread against the current surface and player. Observe the actual result. Expire replies after mode changes, replacement or closure. A dispatched action without acknowledgement blocks an unsafe repeat.

Keep physical and virtual input contributions distinct. Route holds by owner and local player. Release them on expiry, context loss or retirement. A held shortcut fires once per edge. Reentrant input waits for the next eligible dispatch. Verify a controller switch against the actual layout and focus. Test split screen, simultaneous holds, disconnect, modal dialogs and inactive play without disturbing other applications or the physical pointer.

### Localization

Keep ordinary messages in inspectable UTF-8 data. Put executable grammar and UI logic in Rust. Define keys, named argument types and BG3 export metadata once in the owning catalog. Generate Rust accessors and translator diagnostics. A translation can change the word order without editing the caller.

Use ICU4X rules for the language of the selected definition. A translated leaf can use a bounded Rust guest formatter with declared arguments. Never run a package to preview its metadata. Escape substituted text for the destination, preserve game markup and validate nested references, recursion and output size.

Resolve each leaf independently. Try the exact tag, applicable script and language, then English. Honor explicit Chinese scripts and [regional fallback](../crates/i18n/README.md). Within a language use the last valid layer in content order. An empty string is intentional. A missing definition or failing formatter falls back with diagnostics. Replace a catalog atomically after validation and refresh open views. Preserve game handle versions, speaker and listener variants and XML/LOCA round trips. Export only explicitly materialized content. Distinguish a live SDK text update from rebuilding an engine archive.

### Inspect a decision

A player sees the affected item, contributor and recovery choice. An author can expand the [receipt](#outcomes-and-recovery) to see proposals, winners, rejected requests and missing observations. A developer can follow the same identity into a bounded investigation. Preserve age, coverage and uncertainty. Export only selected paths, frames and sensitive evidence. Replay pure logic on copied inputs without executing downloaded native libraries.

### Capture the intended frame

Use one [capture service](../crates/game/capture-color.md) for user shots, series, GIFs, tests and incident previews. Keep color switches and source selection internal. Default to the final BG3 surface with UI, sRGB PNG for stills, and a five-second 10 Hz GIF within 1280 × 720 without upscaling. Support JPEG and combined series plus GIF.

- Bind the request to session, trigger, layer, phase and surface generation. Separate acceptance, actual acquisition and file publication. Record source frame, QPC, known tick, composition, color transform and gaps. A fresh black frame is valid.
- Prefer verified DX11 or Vulkan output. Permit a verified client-window fallback for an ordinary preview. Decline an unproven event, layer or color-critical comparison. Never capture another window or desktop. Preserve an unmodified control.
- Share acquisitions, cap staging and worker queues, and prioritize explicit requests. Keep waits, conversion, encoding, hashing and file I/O off the presentation thread. Retire GPU resources only on completion or verified teardown. Preserve [Vulkan presentation synchronization](https://docs.vulkan.org/guide/latest/swapchain_semaphore_reuse.html).
- Follow the [capture study](../crates/game/CAPTURE.md) for formats and transforms. Process linear light once, preserve SDR white and publish tagged output atomically in the profile. Report discontinuities on resize, HDR change or device loss. Keep actual elapsed time across GIF gaps.

### Capture acceptance

Check reference ramps, channel order, alpha, stride, HDR and SDR, mixed DPI, orientation, both renderers, 1080p and 4K. Use distinct game, UI, overlay and foreign-window markers. Verify event alignment, profile isolation and timing from decoded lossless frames. Include fades, camera cuts, cancellation, saturation and resize. Simulated configurations remain labeled.

A native crash can prevent a fresh capture. Keep an optional bounded CPU preview and the previous complete publication. The external reporter verifies session, lengths, digest, module identities and age. Distinguish exception evidence, process exit and missing evidence.

### Performance and author effort

Targets require measurement. Compare matching clean, media-only, idle Host, instrumented and full-mod runs. Warm up and alternate at least five matched pairs per renderer and route. Report CPU and GPU p50/p95/p99, stalls, RAM, VRAM, startup, reload and dropped samples. An inactive window alone cannot establish frame cost.

| Mode | Target |
| --- | --- |
| Normal play | ≤0.3 ms added p95 CPU per frame and ≤64 MiB Host memory excluding package state |
| Inspector | ≤1 ms added p95 CPU at 10 Hz |
| Deep tracing and incidents | ≤256 MiB trace buffers per session. ≤2 MiB per CPU preview slot, age ≤1 second p95 in active play |
| 1080p still | ≤0.5 ms added p95 render CPU, copy within two frames, durable PNG within 500 ms p95 |
| Series | Same render budget on sampled frames. Check 50 fresh 720p GIF samples and all 16 samples at 4K over four seconds at 4 Hz |

Measure the steps to try a private query, share it, diagnose a missing import and recover a failed [hot replacement](evidence.md#live-development). Count manual declarations and restarts as well as time.

## InAPI adapters

### Loaded combat definitions

InAPI selects a verified executable before reading a world. The
[component bindings](../crates/host/src/player/inapi/components.rs) check
the live slot, size and stride. The [Stats reader](../crates/host/src/player/inapi/stats.rs)
resolves a loaded interrupt by its ECS FixedString key, checks the prototype
identity and copies costs and conditional properties during the server sample.
Resolve references again on the next sample. A profile's package list cannot
establish which definition is active. Only the unique index into a key
array can be reused, after comparing every key and the requested ID.
Read the current value table and its contents even on a match.

[Story](../crates/host/src/player/inapi/story.rs) validates the mapping and
owner, copies names and participants from transient arguments and checks
the signatures needed by Open and combat separately. Both share one set
of installed hooks. The [router](../crates/host/src/player/inapi/routing.rs)
selects a consumer before forwarding Story calls and checks the owner and
phase before servicing server or UI work. The [reaction handler](../crates/host/src/player/inapi/reaction.rs)
joins a single server option to a client UI row by event and participants.
It interprets the supported conditions for the controlled actor. A changed
offer invalidates earlier choices. The displayed option, the ability to
accept and the ability to decline are separate observations. A missing
price can prevent acceptance while leaving decline available.

After dispatch the handler checks the manual interrupt, actual spell,
attacker, target, Story action ID and result independently of the observed
resource change and combat continuation. A miss can complete an attack.
An outstanding ticket never authorizes another dispatch.

### InAPI event delivery

Each source orders its own observations. A [bounded history](../crates/host/src/player/inapi/events.rs)
holds owned changes shared by all readers. Registration and publication
use the same critical section so the initial snapshot includes all changes
through its cursor. Read the next position from history without entering
the engine. An overrun returns the latest snapshot with a gap. An
unavailable observation breaks continuity until a fresh snapshot arrives.

For [UI watches](../sdk/INAPI.md#share-ui-observations), the UI owner
samples each requested live key once per pass. Readers queue references
to the same snapshots. An overrun ends continuity for that reader and
requires a new subscription. Keep pending reads with their original
key and receipts with their owner generation. Dispatch only against a
fresh observation of the submitted revision. Independent observations
share the same physical input recipient.

For a [package event](../sdk/rust/extensions/streams.rs), the
registration owns 64 immutable writes across all routing keys. The
provider commits one typed fact and, for a linked Query, the state after
that write. The session owner serializes Query snapshots with writes.
An observer evaluates its predicate on each matching state. Native
futures share the one-shot wake path. Each developer reader receives
bounded references to the same entries so a concurrent drain never
contends with the producer for the registration. Lost history ends the
reader. Explicitly subscribe again for a baseline. No snapshot recovers
missed facts or intermediate predicate changes.

A [Wasm provider](../sdk/rust/extensions/provider.rs) shares one instance
among its publications. Independent callbacks retain separate instances.
Host reads the catalog through the guest buffer before activation. A
transformed action returns a snapshot, releases the guest and receives
one decision on resumption in the same session transition. The SDK makes
preparation read-only. The provider rechecks its inputs before mutation.
Host validates the entire reply before appending a fact. A fault or failed
append retires the group and ends its readers because its memory may
already have changed. Reload checks every schema, replaces all tokens and
starts fresh state. No guest memory or receipt survives replacement.

A [Wasm caller](../sdk/rust/extensions/consumer.rs) can publish an action
that yields one lookup or call at a time. Host releases the instance
before dispatching to another package and resumes the caller with an
owned response or error. The caller's package identity follows the request.
Replacing a caller cannot undo a provider's write. A Transform participant
has a separate instance and receives only the call identity and prepared
snapshot. It contributes to the same decision as native participants.

For a manual Opportunity Attack, an async subscription reserves its reader
before asking the server for the current question. The initial snapshot
can contain an offer even when Story delivered the notification before
registration. An empty snapshot requires a verified empty server list.
A popup still being constructed cannot supply a snapshot. Story wakes
the sampler for subsequent questions. A revised option keeps its question,
and server removal ends the offer without proving who answered. Use the
action ticket for independent confirmation.
See [the SDK example](../sdk/examples/reaction-stream/lib.rs) and
[developer commands](../crates/host/DEVELOPER.md).

The [health adapter](../crates/host/src/player/inapi/health_source.rs)
marks full handles at client replication boundaries for ordinary current
and maximum HP. The SDL owner checks the original world and identity,
then publishes the latest confirmed pair once per marked target. Component
removal calls for a salt check before reporting permanent loss.

Both journals check the cursor and arm a one-shot signal in one critical
section. A numeric token identifies a native wait. The owner resolves the
live package generation before dispatch and the [SDK](../sdk/rust/inapi/wait.rs)
keeps the Rust waker local. A signal makes a journal read eligible.
Only a decoded update advances the cursor.
