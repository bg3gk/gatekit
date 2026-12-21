# GateKit architecture

See [physical formats](physical-formats.md) for GKM layout, GKSV framing,
resource operations and Prepare publication. GateKit formats and schemas
remain unversioned until publication of the next GitHub release. Assign
first versions at publication. Replace draft layouts directly. Use content
digests for exact matching and cache invalidation during development.

~~~text
Desktop or gatekit CLI → Manager → selected profile → BG3 + Host
                          │                             │
                   Cargo + SDK               native adapters ↔ mods
                          │                             │
                     PAK / GKM                 developer session
                                                        │
                                      Workbench ↔ Tadpole ↔ Candlekeep
~~~

Manager owns profiles, installation and launch. The launch worker can
outlive the desktop. Host runs inside BG3, tracks registrations and routes
typed events, queries and effects. Adapters access the engine. Mods decide
how to respond. The SDK defines their contracts. Tadpole inspects the game
and Candlekeep records the evidence.

## Players

[Create a profile](../README.md#getting-started), choose a renderer and
install packages in [Manager](../crates/desktop/README.md). Each profile
owns its saves, settings and load order. Vanilla omits Host. Playing needs
neither a compiler nor the research catalog.
See [isolation and recovery](../crates/game/player.md).

## Mod authors

Run `gatekit setup` to configure development. Start an empty project with
`gatekit init`, or build a checkout with `gatekit build`. GateKit resolves
the pinned SDK from a GitHub release or a verified local archive. Cargo
owns Rust dependencies and versions. Authors maintain one `gatekit.toml`
for package identity, dependencies, resource mappings and build settings.
Data-only projects need no Rust crate. Generate package manifests and BG3
module metadata from the project, preserving imported extensions and IDs.

`gatekit package` validates resources, any native DLL and the resulting
[package](#packages-and-deployment). `gatekit run -p NAME` builds and deploys to a modded
profile. Keep personal profile names and saves out of shared projects.
See the [SDK](../sdk/README.md) and [package rules](../crates/game/PACKAGES.md).

## Researchers

Install Tools separately. Start with [Candlekeep](../crates/candlekeep/README.md)
and inspect the matching image with [Tadpole](../crates/tadpole/README.md).
Use `gatekit tool` to run the installed programs. Enable `--develop` for a
[local developer session](../crates/host/DEVELOPER.md). Keep experiments
private until their scope and limits are understood.

## Technical contracts and invariants

These sections define the target architecture and acceptance criteria.
The linked guides document the commands and integrations currently available.
Rust examples illustrate interfaces under design.

### Manager and profiles

Desktop and CLI use the same Manager operations. Preview resolves changes on a copy.
The launch worker retains session leases after either UI closes. Manager runs in
any supported writable folder, including one inside the game installation.

#### What belongs to a profile

Manager maps names, IDs and paths to verified directories and stores shared UI layout.
The profile owns all mutable state, including private home, saves, settings, mods,
load order, staging, receipts, captures, incidents and research. An offline volume
makes its profiles unavailable.

Use physical local NTFS paths. Keep permissions and drive mappings intact. Verify
copies before moving, preserve identity on moves and assign a new ID to clones.
Check writers, links and allocated space including caches before cleanup.

BG3 can write before the first SDL callback. Isolate home and game view before
launch. Share only verified immutable media and resolve archives consistently
in BG3 and the media runtime.

#### Packages and deployment

**Packages** handles distribution, installation and dependencies. One project
can produce a standalone PAK for content supported by BG3 alone and a single
GKM containing all static GateKit content, including any DLL. Preserve
module UUIDs and native resource keys across alternative builds. Check
capabilities and save dependencies before substitution. A shared UUID alone
does not establish compatibility.

Discover new GKM files in the selected profile's ordinary BG3 `Mods` folder.
Manual installation selects a new package automatically, subject to validation.
Keep explicit disablement and queue position by ID across updates and file
renames. Report duplicate providers for selection. Leave user files intact.
Read ready resources directly from the installed package where supported.
Extract libraries and only those other files whose consumers require it.
Account for derived data separately. Keep each backing file while a reader,
mapping or consumer can still use it.

1. Inspect manifests, content and generated imports without executing package code. Validate stable package IDs, duplicate owners, architecture, ABI, image support, dependency cycles, path traversal, case collisions, redirects and archive integrity. Installing or enabling expresses intent. No extra trust ceremony.
2. Resolve only required capabilities and active options. An engine adapter names the builds it supports. A consumer of a portable operation need not know the executable. Resolve hard edges before hints, break ties deterministically and retain disabled selections.
3. Preview missing or ambiguous operations, reverse dependencies and affected behavior. Report which feature remains available. A live probe can still fail after a successful preview. Use the [same dependency graph](../crates/manager/src/packages/compatibility.rs) for an installed or hypothetical selection.
4. Assemble ordinary PAKs, projects, loose assets and GateKit packages in [content order](#prepare-content). Give each destination one materialized owner. Verify the expected revision, stage on the destination volume, journal replacements and publish receipts atomically.
5. Recover an interrupted transaction under an exclusive lease. Preserve unrelated edits. Readers cannot recover pending writes. Apply the same inventory-last rule to Manager updates. Keep optional Tools independently replaceable.

#### Launch and lifetime

Acquire the workspace lease before the view lease. Prepare the selected renderer, store and private view. Tie the process handle, creation time and image to this session. Distinguish Manager's media-only launch, empty Host, active mods and a clean control.

Track startup, renderer readiness and world entry independently. For a direct save verify slot, level and running client/server pair. A lock or a launch marker alone cannot prove the game is alive. Reconcile stale markers after a crash or reboot. A [startup receipt](../crates/game/src/profiles/activation.rs) covers the identified activation only.

Preserve unsaved work if Manager closes. Stop or recover only the matching process. Retain leases until the last writer exits. Test two profiles in both launch orders, both renderers, simultaneous writes to one profile, interrupted deployment, a missing drive and a game surviving UI failure. Verify transient filesystem and registry activity, ports, overlay, cloud and achievements independently.

#### Persistence and authority

| Lifetime | Key and behavior |
| --- | --- |
| UI or session | Activation and surface generation. Expire actions on replacement. |
| Profile | Package ID and explicit user choices. Keep unknown owners' data intact. |
| Campaign and character | Verified campaign and actor identity. Preferences can follow an actor to an earlier save. |
| Save revision | Exact successful engine transaction, slot and archive revision. A newer save in the same campaign cannot substitute. |
| Guest | Independent local state under confirmed identity. Stay temporary when authority or identity is uncertain. |

**Storage** offers three persistent scopes through one interface. Profile
holds local defaults. Campaign holds preferences in that profile under a
verified GameSessionID across save branches. Save holds the exact world
revision inside the LSV. Transferring one LSV transfers all Save records
without importing personal Profile or Campaign values.

Manager, tools and mods can read any owner's records in the selected
context. Public records offer a supported contract. Internal records may
change without notice. Expose metadata and bytes for unknown schemas.
Only the owner writes through the SDK. Other mods request changes through
its exported operations. Keep unknown records intact even with no mods
enabled. Host must participate independently of the active package list.

Include the records and a separate snapshot of actual activation in the
engine's save transaction. Capture IDs, versions, build digests, order,
options, conflict decisions and schema digests. Exclude package files
and local paths. Retained records do not imply active packages. Confirm
the published archive and world generation before committing a revision.
Slot names and game IDs can survive overwrites. Distinguish missing data
from unreadable or unsupported data. Preserve originals on failure.
Check cancellation, branch copies, deletion, reset, reconnect and
interrupted publication against the [save boundary](../crates/host/STORAGE.md).

Report module differences, observed resource references, world and Story
state, and stored records separately. Show uncertainty. Warn that saving
without Host can discard GateKit data and that restoring packages may
leave lost objects unrecovered. Offer backup and a preview of restoration
in the current or a new isolated profile. Preserve personal data and let
the player attempt to continue where BG3 permits.

Never infer multiplayer authority from a local player count. Verify side, replication, campaign and effective simulation packages before accepting shared effects. Revalidate on dispatch and authority change. Deduplicate retries only within a known session window. Keep unsupported simulation unavailable and independent cosmetic behavior usable.

### GateKit Network Service

Offer one optional elevated setup at installation or first use of Manager.
The installed GateKit Network Service manages GateKit network rules for all
current and future profiles. Manager, CLI, BG3 and mods run without
elevation. Offline use requires no service. Ordinary profile operations,
including rule repair, relocation and removal, require no further UAC
prompts. Explicit service maintenance and removal may require elevation.

Support native BG3 Internet multiplayer as well as LAN. Preserve online
lobby creation and discovery, hosting, joining, invitations, direct
connection and reconnect through the supported game and store routes.
Keep the service out of account sign-in, matchmaking and game traffic.
Verify each route against the same stock game and store configuration.
Report unavailable account, platform and cross-play combinations separately.

Keep networking off by default and store each profile's choice independently
of firewall state. Authenticate the caller and verify authority over the
profile and both game images. Keep the service executable protected from
unprivileged replacement. Accept only narrowly defined operations for
verified GateKit profiles. Derive both exact executable paths internally.
Keep LAN inbound UDP limited to Private networks and LocalSubnet. Determine
Internet capabilities separately from verified game and store requirements.
Use only the access required by the selected mode. Do not widen LAN rules
to all remote addresses or disable profile isolation.
Never accept arbitrary programs, commands or firewall policies. Preserve
unrelated rules and remove owned rules on retirement. Keep profile data
inside the profile. The service owns only its system integration.

Launch enables network capabilities only after verifying the requested
profile's applicable policy for the selected renderer and mode. Missing or
inconsistent authorization leaves the renderer offline with diagnostics.
Network access grants no additional storage authority.

### Runtime and SDK

A Rust operation is a query, event or effect. Specify side, phase, identity,
units and failures for every caller, from the console to a published mod.
An internal function needs no operation ID.

#### Registration lifetime

Host owns registration lifetimes, even after a guest trap. Keep a subscription
for the activation or a shorter scope. Dropping it requests cancellation.
Drain in-flight calls before releasing code. Revalidate weak handles when
deferred work completes.

#### Share only what needs a boundary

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

#### Choose execution by cost and lifetime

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

#### Dispatch

1. Resolve only used operations. `require` makes absence a dependency failure. Optional acquisition returns an availability result. Dynamic lookup gets a runtime check. Preserve the identity of the caller through service calls.
2. Install one implementation per operation and context. A missing or ambiguous implementation cannot receive calls. Stage subscriptions before activation. Reject synchronous cycles and invoke package code outside Host locks.
3. Borrow engine data only on its owning thread and phase. Deliver one immutable batch per compatible observation. A synchronous fit must finish in that phase. A deferred effect returns a ticket. Defer reentrant subscription changes until the next valid boundary.
4. [Resolve contributions](#composition-and-conflicts), recheck authority and generations, then submit. Dispatch never waits for a tool or worker that needs the game thread.

Change the contract generation when units, authority, order, phase, lifetime or completion semantics change even if the fields still match. A relocated function with equivalent verified behavior needs only a new binding. Package version, state schema, ABI, contract generation and executable identity evolve independently. Retire incompatible prototypes directly.

### Composition and conflicts

A player should be able to keep a dye, choose a helmet rule for dialogue and leave the rest of both mods active. Resolve the smallest disputed property. Preserve the input, contributors, decision, submission and observed outcome.

#### Four independent decisions

| Question | Rule | Precedent |
| --- | --- | --- |
| Which packages start? | Resolve required dependencies before optional ordering hints. Reverse the order on shutdown. | [LOOT](https://loot.readthedocs.io/en/latest/app/sorting.html) |
| What reaches the private game view? | Apply ordered edits against identified inputs. Show the affected record and field. | [xEdit](https://tes5edit.github.io/docs/5-conflict-detection-and-resolution.html), [TweakXL](https://github.com/psiberx/cp2077-tweak-xl/wiki/YAML-Tweaks) |
| When can code act? | Share compatible event sources. Keep preparation, observation and mutation phases explicit. | [Fabric](https://docs.fabricmc.net/develop/events/), [Factorio](https://lua-api.factorio.com/latest/auxiliary/data-lifecycle.html) |
| What wins at runtime? | Use the property's composition rule. Ordering alone can leave the last writer in control. | [Harmony priorities](https://harmony.pardeike.net/articles/priorities.html) |

#### Prepare content

**Resources** covers static game and mod data. Identify a record by its
type and stable human-readable ID. Keep scoped native keys separately.
Display labels and paths may change independently. Numeric indices belong
to a retained catalog generation. The type owner alone supplies its schema.
Consumers declare the type and required schema contract. Without a
schema allow inspection of the index and lossless extraction of stored
files. With the compatible schema, structured resources must round-trip
through editable output with the same field and patch semantics.

- **Build** reads unpacked projects from `Data`. Use type-defined default
  directories, explicit mapping overrides and diagnostics for ambiguous
  matches. Keep asset conversion separate from container compression.
- **Prepare** resolves the selected profile before launch. Run bounded
  Rust generators in isolated Wasm after static inspection. Order their
  work by declared dependencies, reject cycles and validate outputs as
  a group before publication. A generator reads resolved inputs and
  contributes at its owner's queue position. Track input revisions,
  schemas and generator identity when reusing results.
- **Runtime** uses Host and verified engine adapters to deliver the
  selected content to actual consumers. Keep live state in Storage.

Use declarative composition per type. A later replacement wins its field
in content order unless an applicable player decision overrides it.
Distinguish omission, reset, explicit values including empty values, and
deletion. Track inheritance and provenance down to the operation within
the build. Recompute affected descendants when a parent changes. Explain
results in package details and conflict views.

Integrate with engine discovery, lookup and range reads according to each
consumer's requirements. Support hot reload wherever verified. Track
prepared, routed and actually adopted generations separately. Stage
related changes together, keep the working generation on preparation
failure and verify release before retirement. Report the required reload
boundary or an unknown outcome when live adoption cannot be established.

Resolve aliases, selectors, anchors and linked records against one input revision. Use the [content resolver](../crates/game/src/content/changes.rs). `Set` replaces a field, `Add` deduplicates, `Append` can repeat, `Remove` removes matches. A relative insertion needs a unique anchor. Show when a later whole-record replacement discards an earlier field edit.

Two mods can extend the same spell list. Coalesce the same spell ID, retain distinct members and check linked choices and progression counts. Two different implementations of one spell need an explicit rule. Never infer equivalence from the display name. Generate a derived patch against the selected inputs where useful, as in [Synthesis](https://mutagen-modding.github.io/Synthesis/). Invalidate it on input changes. Preserve originals and report collisions in opaque formats.

#### Protect physical resources

Host checks a static claim against the exact image, module, relative interval, representation and access. For a dynamic claim include storage identity, world, instance generation, field interval and allowed phase. Separate names do not separate overlapping bytes. Reuse of an address, entity or slot never transfers ownership.

Share equivalent observations through one sampling point. Refuse incompatible overlapping modifications before installation. Permit independent fields unless a joint invariant forbids it. Unregistered native activity remains unattributed. Moving a package in the load order cannot make conflicting native changes safe.

#### Resolve meaning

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

#### Outcomes and recovery

A ticket records acceptance. Track the decision, dispatch, acknowledgement and independent observation separately. Include participant generations, target revision, phase, binding revision and rule. A lost acknowledgement can mean the effect already happened. Suspend unsafe retries.

If a mod hides a helmet and BG3 subsequently writes the same value, comparing the Boolean cannot prove ownership. Release only the final applicable lease and only against the same instance, generation and expected revision. Preserve external changes. Report uncertain recovery.

Exercise [ownership](../crates/host/tests/ownership.rs) with aliases, opposite discovery orders, identical and conflicting requests, replacement objects, stale preferences, a refused commit and same-value external writes. Replaying recorded inputs must explain the original decision without loading a mod.

### Interaction and diagnostics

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

#### UI and input

A mod can describe its settings in Rust and leave focus, device routing and presentation to the host. A custom surface can reuse the same actions. Compare [BG3 MCM](https://github.com/AtilioA/BG3-MCM/blob/main/wiki.md) for mod-owned settings and change events.

A [surface](../crates/host/UI.md) identifies its owner, local player, mode, generation, revision and authority. Publish stable keys, roles, text, bounds with units, supported actions and known visibility. Shared observations can lack a player or input authority. A dialogue answer in a view model can be hidden while speech continues.

Query by role and key. Reject ambiguous or disabled targets. Stage commands until the submission succeeds. Dispatch on the owning UI thread against the current surface and player. Observe the actual result. Expire replies after mode changes, replacement or closure. A dispatched action without acknowledgement blocks an unsafe repeat.

Keep physical and virtual input contributions distinct. Route holds by owner and local player. Release them on expiry, context loss or retirement. A held shortcut fires once per edge. Reentrant input waits for the next eligible dispatch. Verify a controller switch against the actual layout and focus. Test split screen, simultaneous holds, disconnect, modal dialogs and inactive play without disturbing other applications or the physical pointer.

#### Localization

Keep ordinary messages in inspectable UTF-8 data. Put executable grammar and UI logic in Rust. Define keys, named argument types and BG3 export metadata once in the owning catalog. Generate Rust accessors and translator diagnostics. A translation can change the word order without editing the caller.

Use ICU4X rules for the language of the selected definition. A translated leaf can use a bounded Rust guest formatter with declared arguments. Never run a package to preview its metadata. Escape substituted text for the destination, preserve game markup and validate nested references, recursion and output size.

Resolve each leaf independently. Try the exact tag, applicable script and language, then English. Honor explicit Chinese scripts and [regional fallback](../crates/i18n/README.md). Within a language use the last valid layer in content order. An empty string is intentional. A missing definition or failing formatter falls back with diagnostics. Replace a catalog atomically after validation and refresh open views. Preserve game handle versions, speaker and listener variants and XML/LOCA round trips. Export only explicitly materialized content. Distinguish a live SDK text update from rebuilding an engine archive.

#### Inspect a decision

A player sees the affected item, contributor and recovery choice. An author can expand the [receipt](#outcomes-and-recovery) to see proposals, winners, rejected requests and missing observations. A developer can follow the same identity into a bounded investigation. Preserve age, coverage and uncertainty. Export only selected paths, frames and sensitive evidence. Replay pure logic on copied inputs without executing downloaded native libraries.

#### Capture the intended frame

Use one [capture service](../crates/game/capture-color.md) for user shots, series, GIFs, tests and incident previews. Keep color switches and source selection internal. Default to the final BG3 surface with UI, sRGB PNG for stills, and a five-second 10 Hz GIF within 1280 × 720 without upscaling. Support JPEG and combined series plus GIF.

- Bind the request to session, trigger, layer, phase and surface generation. Separate acceptance, actual acquisition and file publication. Record source frame, QPC, known tick, composition, color transform and gaps. A fresh black frame is valid.
- Prefer verified DX11 or Vulkan output. Permit a verified client-window fallback for an ordinary preview. Decline an unproven event, layer or color-critical comparison. Never capture another window or desktop. Preserve an unmodified control.
- Share acquisitions, cap staging and worker queues, and prioritize explicit requests. Keep waits, conversion, encoding, hashing and file I/O off the presentation thread. Retire GPU resources only on completion or verified teardown. Preserve [Vulkan presentation synchronization](https://docs.vulkan.org/guide/latest/swapchain_semaphore_reuse.html).
- Follow the [capture study](../crates/game/CAPTURE.md) for formats and transforms. Process linear light once, preserve SDR white and publish tagged output atomically in the profile. Report discontinuities on resize, HDR change or device loss. Keep actual elapsed time across GIF gaps.

#### Capture acceptance

Check reference ramps, channel order, alpha, stride, HDR and SDR, mixed DPI, orientation, both renderers, 1080p and 4K. Use distinct game, UI, overlay and foreign-window markers. Verify event alignment, profile isolation and timing from decoded lossless frames. Include fades, camera cuts, cancellation, saturation and resize. Simulated configurations remain labeled.

A native crash can prevent a fresh capture. Keep an optional bounded CPU preview and the previous complete publication. The external reporter verifies session, lengths, digest, module identities and age. Distinguish exception evidence, process exit and missing evidence.

#### Performance and author effort

Targets require measurement. Compare matching clean, media-only, idle Host, instrumented and full-mod runs. Warm up and alternate at least five matched pairs per renderer and route. Report CPU and GPU p50/p95/p99, stalls, RAM, VRAM, startup, reload and dropped samples. An inactive window alone cannot establish frame cost.

| Mode | Target |
| --- | --- |
| Normal play | ≤0.3 ms added p95 CPU per frame and ≤64 MiB Host memory excluding package state |
| Inspector | ≤1 ms added p95 CPU at 10 Hz |
| Deep tracing and incidents | ≤256 MiB trace buffers per session. ≤2 MiB per CPU preview slot, age ≤1 second p95 in active play |
| 1080p still | ≤0.5 ms added p95 render CPU, copy within two frames, durable PNG within 500 ms p95 |
| Series | Same render budget on sampled frames. Check 50 fresh 720p GIF samples and all 16 samples at 4K over four seconds at 4 Hz |

Measure the steps to try a private query, share it, diagnose a missing import and recover a failed [hot replacement](#live-development). Count manual declarations and restarts as well as time.

### Research and bindings

A researcher can try an observation in a private Rust function without
publishing, creating a provider crate or registering a second database.

#### Work in the selected world

Query Candlekeep, then select an actor, surface, model or event in the Rust console.

Keep a one-shot watch until a match, cancellation or scope exit. Compare with an unchanged actor using the same template. If the model was replaced, report both identities. Never follow a reused address or assume two cameras share a visual.

Investigate missing fields and events in the [live workbench](#live-development).
Test a local Rust adapter against bounded observations. Record side, lifetime
and control results. Capture process identity, fingerprints, timing and
evidence references automatically.

#### Three different claims

| Claim | Evidence needed | Example of a failure |
| --- | --- | --- |
| Location | Exact image, module, range, method and supporting observation | The same name matches two routines. |
| Read | Valid representation, object identity and lifetime, thread, phase and a control | The model belongs to the inventory copy. |
| Action | Calling convention or write semantics, preconditions, authority, observed effect and release behavior | The field changes but a later pose update overwrites it. |

For example, the [world adapter](../crates/host/src/player/world.rs) selects a layout for the executable and checks the authority table and method against that image. A symbol lookup cannot decide whether the current client is the local authority. If a patch changes only the method, retain independent observations and suspend the dependent action.

A valid read can survive withdrawal of an action. An inferred [cross-image match](../crates/candlekeep/README.md#correspondence-between-executables) is a lead. Recheck affected claims on each advertised build and renderer. Keep competing interpretations and negative results. An observation with missing coverage cannot establish absence.

#### Recording a finding

Record the subject, observation, repeatable check and limits. Tools fill in identities and provenance. One observation can support many symbols. Record it once and link each conclusion to it. Repeating the same submission adds no revision. Preserve new evidence, disagreements and corrections.

> **Dialogue answer text.** Preserve inline formatting and distinguish the body from numbering and skill labels. Text alone cannot identify the dialogue node.

No test, trace or screenshot is required per symbol, field or instruction. Test behavior such as selecting the right actor or restoring an override. Keep a small fixture when it captures a failure that would otherwise be hard to reproduce. A note about a location cannot establish that an action works.

#### One knowledge store

The [native SDK](../sdk/README.md#engine-providers) accepts a package's own bindings.

[Candlekeep](../crates/candlekeep/src/schema.sql) stores [operation-specific evidence](../crates/candlekeep/src/research.sql) alongside symbol records. Preserve stable subject identity across renames, aliases, types, fields, globals and cross-image correspondences. A local symbol number, display name or address is insufficient as a portable key.

Each assertion refers to the subject, image, module, renderer, operation, provenance, evidence digest and revision. The workbench can compute the digest from the note and its context. Keep the distinction between candidate, fixture, verified and stale. Record withdrawals against the expected evidence revision. Never let a delayed review invalidate a newer result. Readers resolve one consistent revision.

**Migration checks before retiring a source**

1. Inventory the source, including manual bindings, layouts, build tables, tests and pending observations. Preserve source identities and explicit exclusions. Verify imported mappings before relying on them.
2. Use a consistent read snapshot including committed journal data. Reconcile every entry in the revision feed against its source, including changes to older symbols. Compare a portable export and a fresh reconstruction by identity, facts, source digests, links and revision history. Exercise ambiguous aliases, contradictory claims, stale actions with valid reads and both renderers. A row count alone cannot show fidelity.
3. Route research consumers to Candlekeep. Move profile-owned save and module observations behind [profile storage](#persistence-and-authority). Keep private evidence at its owner and reference it by digest and scope. Check historical receipts and report unresolved references before removing any original. Follow the [finding documentation rules](../AGENTS.md#bg3-research).

A player package contains only the immutable binding data needed by its operations, generated from the selected revision or supplied by the author. No writable catalog, researcher installation or global approval is required to use a private binding.

#### Knowledge and index storage

| Data | Lifecycle |
| --- | --- |
| Reviewed names, comments, layouts, bindings, evidence and their history | Keep for every covered build, regardless of size, age or current use. Version shareable records in Git as stable text files under [Candlekeep data](../crates/candlekeep/data). Keep edits local to the affected records. Keep private findings with their owner. |
| Working SQLite catalog | Local. Restore shared records without BG3 or any cache. Merge updates by stable identity and revision, preserving local work and surfacing conflicts. Keep unpublished changes until reconciled. |
| Function fingerprints, lookup indexes and speculative matches | Separate, bounded local cache outside Git and release packages. Evict only reproducible entries. |

On a new machine the workbench loads the catalog and automatically indexes each selected local image on first use. Reuse a complete index keyed by image SHA-256 and algorithm version. Build off the game thread and publish atomically. Rebuilding or deleting a cache must leave knowledge, revisions, manual bindings and exclusions unchanged. Automated matches remain suggestions until reviewed.

If an old image is unavailable, keep its known facts readable and report which comparisons are unavailable. Before discarding its last index, preserve any unique evidence needed for reviewed correspondences. A newer executable cannot reproduce an older image's index.

#### From a finding to Rust

Reject ambiguous bindings. Typed decoding still needs a checked implementation. A portable descriptor cannot prove an arbitrary pointer is live. A new local adapter may supply its own descriptor instead of a catalog export. Unverified observations remain development results. A released managed operation checks the supported image and live conditions independently.

**Provider is a role.** The function supplying a live operation checks the actual module and object, handles native layout and ownership, and returns a value or submits an effect. A small binding can express these choices directly. Use a dedicated adapter when several sites, phases or renderers jointly implement one operation. A pure computation needs none.

**Managed by default.** Infer owner, image, registration lifetime and generation from the context. Supply only facts the system cannot infer, such as a valid sampling phase or restoration rule. Host checks physical claims, delivers shared observations and accounts for release. The [session table](../crates/host/src/contracts.rs) is transient. It serves a different purpose from evidence storage.

**Direct when necessary.** A native mod can implement a private operation outside the managed binding API without changing GateKit. Keep unsafe code at the smallest boundary. The author owns thread affinity, validation, coordination, teardown and failure handling. Report unknown ownership or cleanup honestly. Host cannot arbitrate invisible writes, undo arbitrary native code or promise its safe unload. Ordinary mods receive no developer channel through this route.

### Live development

Add a previously unknown native operation, try it, revise it and remove it while BG3 stays in the same world. Keep a small resident Host responsible for session identity, dispatch gates, generation ownership, retirement and recovery. Gameplay adapters and mod policy belong outside that permanent boundary.

#### One workbench

`--develop` enables an asynchronous local connection for the selected profile. Use this spelling throughout the CLI, launch settings and tools. Without it, leave the research endpoint closed. Only the developer context receives tool access. Enabling it does not give installed mods control of the workbench. The in-game console, inspector, CLI and editor use the same Rust operations. Bind the connection to profile identity, process handle and creation time, session, world generation, image and renderer. Reconnecting a tool revalidates the session. Old requests cannot follow a reused PID or a new world.

| Inside the game | Outside the game |
| --- | --- |
| Select an instance, mark an event, borrow a live object briefly, copy a snapshot, apply an accepted change | Compile Rust, index evidence, compare captures, run analysis and prepare replacements |
| Inspect jobs and results, cancel, retry with a new selection, propose a finding | Own tool lifetimes, storage, transport limits, cancellation and cleanup reports |

Expose the **full installed tool surface** through the developer SDK. Derive discovery, help and checked calls from [Tadpole's operation catalog](../crates/tadpole/api.json) and [Candlekeep's Rust API](../crates/candlekeep/README.md#automation-and-the-rust-api). Preserve access to new or specialized operations through versioned requests while conveniences catch up. Check parity against the actual catalogs. Include image analysis, watches, traces, decompilation, comparisons, changes, evidence review and revision feeds. Stream or page large outputs. Report missing optional backends and support attaching them later.

Console Rust runs in a bounded guest or a Tools task with a session handle.

#### From one command to a large mod

- Dispatch built-in inspection commands and existing functions immediately. Compile new expressions, functions and event handlers in a warm incremental Rust workspace. Preserve owned values and definitions across submissions without replaying initializers. Stage state and managed effects until the submission succeeds. A direct native action may already have changed the world. Event handlers use the same activation rules as mods.
- Retain selections, history and snapshots with their original identities. Invalidate live handles when the relevant generation changes. A saved snapshot can still explain an earlier frame.
- Start with an ordinary Cargo project. Prebuild SDK dependencies. Key caches by target, compiler, flags, features and dependency inputs. Use low optimization during iteration and optimize for release. Offer independent reload units along feature boundaries when measured rebuild costs justify them. Measure single-file changes, shared interfaces and full rebuilds in projects of 100 and 200 files.
- Rebuild the dependency closure of the edit. A changed shared type, macro or contract may invalidate many consumers. Stage them together or report precisely which consumer blocks publication. A change to an unrelated settings panel must leave combat subscriptions alone. Keep the world and the other side's state alive even when one client module resets.

A developer can name a package or ask the workbench to track its Cargo inputs. Both paths submit the same transaction. Subscribe before switching so a synchronous first fit cannot be missed. Resolve `reload` only on commit. A rejected edit returns an error. Expire the wait on cancellation, overflow or target replacement.

~~~rust
let fits = dev.watch_fits(item)?;
let change = dev.reload(package_id).await?;
let fit = fits.for_revision(change.revision()).await?;
dev.compare_with_baseline(fit)?
~~~

#### Replace one generation

The [current reload protocol](../crates/host/DEVELOPER.md#reload-in-the-running-profile) supplies the starting point. Extend the transaction to registrations, contracts, native adapters and state.

| Step | Required behavior |
| --- | --- |
| Prepare | Build a candidate in a distinct artifact. Validate imports, image, layout, resource claims, state schema and budgets. Probe on copies with gameplay writes disabled. Keep A live. |
| Quiesce | At the owning boundary close admission to affected A callbacks. Drain or invalidate outstanding work, including deferred UI, worker and GPU completions. Progress asynchronously. Keep unrelated operations running. |
| Commit | Recheck dependencies and object generations. Transfer owned state explicitly, attach new resources and publish the complete B dispatch table once. A failed preparation leaves A intact. Roll back partial attachment before resuming A. |
| Retire | Revoke A handles and leases. Release only resources still owned by A. Account separately for stopped delivery, released resources and actual library unload. |
| Recover | If restoration is uncertain, quarantine the affected operation, explain the outstanding resource and require a restart when safe progress cannot be established. Never replay an uncertain side effect. |

For stateful edits export owned values at an agreed boundary, validate against the candidate and import before publication. Detect changes since a snapshot. Recopy or reject stale state. On incompatibility retain A and offer an explicit reset of that unit. A new revision cannot silently inherit an old pointer, callback or task.

#### What can be reversed?

| Edit | Unit of recovery |
| --- | --- |
| Change a Rust function | The edited unit and any consumers whose contract changed. Check the new revision with a real request. A successful build alone proves nothing about delivery. |
| Change a material, texture or mesh | A live preview where a verified adapter exists. Pin the original resource and dependent views, validate the entire edit, publish at the render boundary and retain a checked baseline. Confirm apply and restore on decoded frames. An archive override alone cannot update an already resident resource. |
| Change an engine interaction | The owned callback, registration and reversible state. An irreversible game action remains part of the world even after removing the code. |

#### New native code

The resident side owns stable entry points and counts in-flight calls **before** consulting a replaceable target. Serialize admission and closure. A callback that requests its own retirement must return before draining can finish. Never let the engine retain a function in an unloadable image. A new source attaches at a verified lifecycle point using a resident relay, even when no consumer existed at startup. If no suitable attachment phase is reachable, report that limitation.

Use an existing relay only for a matching native signature and phase. When a new signature is necessary, the developer can build a small Rust adapter with its own entry point and load it into the current process. Keep that entry stable while swapping its implementation behind the gate. Share it across compatible listeners. Retire the adapter itself only when BG3 can no longer enter it. Keep any still-reachable entry pinned and include it in the session budget.

Build native candidates side by side. Keep initialization outside [the loader lock](https://learn.microsoft.com/en-us/windows/win32/dlls/dynamic-link-library-best-practices). Unload only after every callback, task, thread, allocation, destructor and foreign reference into the image has retired. Pin doubtful images, bound retained generations and bytes, and stop admitting new versions before exhaustion. Unlimited DLL accumulation fails the long-session goal. Direct native code can crash before rollback. A fundamental Host change may require relaunch. Disconnecting Tools leaves the last committed mod revision running. Drop temporary research leases, report uncertain cleanup and allow a fresh coordinator to inspect the remaining state.

#### Prove a new source

Start without the target observation. Add a source after world entry, confirm a previously unavailable event on an independent control and change its logic. Reject a bad candidate. Publish a good one. Confirm exactly one answer per event, reject stale work, detach and verify the baseline and other listeners. Record process, world, level and save continuity throughout. A new consumer of an existing raw event cannot pass this test.

Repeat across a long session. Include replacements during dispatch, tool disconnect, cancellation, partial failure and a held native reference. Measure cold and warm compile, preparation, first game callback, observed effect, frame impact, retained bytes and failed recoveries separately. Time to a requested screenshot bounds when the change became visible.

Track the **90% hot-work goal** on a declared mix of distinct author tasks, investigations and new engine operations. Report each group, unsupported cases, game restarts, level transitions and save reloads separately. Repeated edits to one rule count as stress samples. They cannot inflate coverage.

### Workspace and delivery

Start with a module in the crate that owns the behavior. Give it a separate crate when another independently built target needs it, or its dependencies, process or release boundary must stay isolated. Use Cargo features for optional integrations. A package boundary is independent of source layout.

#### Dependency direction

Arrows mean “builds against”. A process connection or a dynamically selected service does not require linking the implementation.

~~~text
desktop → manager → game → packages → sdk
                      │         └──→ i18n → sdk
                      └──→ binary

host → packages, sdk, i18n, session
media, vulkan-canary, game → session
native mod, Wasm guest → sdk + imported service crates

workbench → manager, session, tadpole → candlekeep → binary
qualification → workbench, host (test harness only)
~~~

`packages` and `session` let game-side DLLs share contracts without linking the launcher or desktop. Keep platform APIs out of portable service types. In a Wasm build enable only SDK values, codecs and guest entry points. Native player components never link the compiler, Tadpole, Candlekeep or proof tooling.

#### Workspace ownership

Paths below are relative to [crates](../crates). Keep a separate executable only when it serves a distinct audience or process requirement.

| Component | Responsibility |
| --- | --- |
| `overlay` | Embedded GPUI scenes, glyphs and presentation for host-owned views. Leave game input and session state to Host. |
| `desktop` | GPUI shell, view state, selections, input, artwork, status and accessibility. Route commands to Manager. Move exercises to tests. |
| `manager` | Headless application operations and CLI. Own profile discovery, sidebar layout, selection, shortcuts, updates, diagnostics and progress. |
| `game` | Installation, verified private view, AppContainer, content deployment, store and cloud behavior, launch leases, workers, monitoring, recovery, save library and incident files. Keep mutable state here. |
| `packages` | Provide pure manifest inspection, dependencies, contract checks, ordered edits and portable resource decoding. Keep deployment writes in `game`. Hosts consume a resolved snapshot and revalidate artifacts. |
| `session` | Provide identity, bounded IPC, frame requests, transport, color conversion and shared OS primitives. Give each producer one owner. Keep encoding and reporting off render threads. |
| `media` | Retain the private media DLL for launches without Host. Reuse its media resolution inside the player build. |
| `vulkan-canary` | Keep the independently loaded Vulkan capture layer. Place the DX11 equivalent beside its actual presentation owner. Both use `session`. Move diagnostic probes to Tools. |
| `host` | Keep the resident runtime, activation, world and storage events, scheduling, service exchange, binding ownership, guest stores and composition. Group equipment, input, UI and display adapters by domain. Keep developer endpoints small. |
| [sdk/rust](../sdk/rust) | Standalone crate for value types, contexts, fields, services, checked entry points and generated metadata. Keep declaration generation off the frame path. No dependency on Host. |
| `i18n` | Catalog data, plural and template resolution, typed parameters, game handles and export. Inject formatter execution through a narrow interface. The catalog reader stays usable offline. |
| `binary` | Common image identity, PE and signature primitives. No profile, runtime or database dependency. |
| `tadpole` | Independent Rust API and CLI for live and offline investigation. Keep the debugger, jobs, traces, scans, analysis, decompilation and backend selection here. |
| `candlekeep` | Independent Rust API, CLI and evidence store. Own symbol identity, image correspondence, revisions and research claims. |
| `workbench` | Coordinate development sessions, console compilation, inspection and capture review. Keep packaging, validation and release commands with their respective libraries. |
| `live-provider` and `qualification` | Combine reviewed replays, fixtures, frame checks and trace comparisons under **qualification**. A replay has no authority to dispatch live effects. Move reusable decoders to their data owner. |
| `path-probe` | Keep isolation and input probes as separately launchable test executables under qualification. They must work without loading the subsystem under test. |

#### Files and the running world

Start **Oghma** as a read-only workbench module over the [archive, LSF, stats and localization readers](../crates/game/src/content). Resolve a displayed line to a handle, winning profile override, dialogue and timeline. Compare a copied save's facts with a live event. File provenance, stored state and live observation remain distinct. Key derived indexes by inputs and profile revision. Compare coverage, unresolved references, peak space and latency against [LSLib](https://github.com/Norbyte/lslib). Extract a separate library only when independent consumers need it.

#### Deliverables

- **Manager** bundles desktop, CLI, launch worker, player runtime, media, renderer support, the optional GateKit Network Service executable and notices. Verify operation on a machine without development dependencies.
- **Tools** deliver workbench, Tadpole, Candlekeep, the [portable research catalog](#knowledge-and-index-storage), research backends, validators and export tools. Verify a fresh install offline, first without game files, then with a local image and an empty index cache. Ordinary Manager installation and play skip research indexing. Standalone CLI use remains possible. Select or provision the Rust toolchain separately from the player installation.
- **SDK** includes Rust declarations, build tooling, [template](../sdk/template) and [examples](../sdk/examples). Keep `first` and `second` as independent service peers. Use `guest` for Wasm and `binding-check` for native registration. Retain play clock, save and story probes, resource edits and translations as separate consumers. Keep research-only experiments outside release samples.
- **Tests** compare packaged inventories, headers, imports, tool availability, target dependency graphs and actual loaded modules. Audit embedded source strings, generated tests, build helpers, shaders and bundled interpreters as well as file extensions. Check [Tadpole's JS adapters](../crates/tadpole/src/dbi.rs) and [ABI tests](../sdk/rust/tests/abi.rs) explicitly. Replace first-party executable fragments with Rust or obtain an individual exception under [AGENTS](../AGENTS.md#code-and-contracts). Keep required notices.

#### Integration checks

1. Reconcile knowledge sources and establish the portable SDK boundary. Verify that a private operation and an exported peer service build without Tools or launcher dependencies.
2. Separate player and research dependencies. Run a Rust guest, a catalog and a native observer together in a private profile. Verify that the package contains only declared dependencies.
3. Verify [new-source replacement](#prove-a-new-source) and recovery with a native provider and two independent consumers.
4. Verify a clean player distribution without a compiler or writable research database. Include only the inputs required to run the selected packages.
