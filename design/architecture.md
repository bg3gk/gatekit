# GateKit architecture

[Install Manager](../README.md#getting-started) to play.
Use the [SDK](../sdk/README.md) to build a mod and
[Tools](../crates/host/DEVELOPER.md) to inspect a running game.

~~~text
Desktop or CLI → Manager → launch worker → BG3 inside a private profile
                  ↑                         ├─ media and renderer support
Cargo + SDK → PAK or GKM                    └─ Host ↔ native and Wasm mods
                                                ↕ developer session
                                    Workbench → Tadpole → Candlekeep
~~~

## From a profile to a running game

1. [Desktop](../crates/desktop/README.md) and CLI share Manager operations.
   A [profile](../crates/game/player.md#organizing-profiles) identifies a physical
   directory, its game installation and all mutable game data. Share only
   verified immutable media. Keep identity on moves and assign a new ID to clones.
2. Manager resolves [content](../crates/game/PACKAGES.md) in profile order.
   A project can supply a standalone BG3 PAK or a GKM with GateKit code and
   resources. Check capabilities and save dependencies before substitution.
   The [format contracts](physical-formats.md) cover packages, saves and Prepare.
3. The launch worker isolates the private home and game view before BG3 starts.
   It retains leases across UI exit. Vanilla omits Host. Engine adapters require
   an exact supported image. Check [launch, recovery](installation.md#launch-and-lifetime)
   and [network access](installation.md#gatekit-network-service) separately.
4. Host runs inside BG3. It owns activation, scheduling and registration lifetimes.
   [InAPI](../sdk/INAPI.md) exposes game observations and actions. Mods supply
   policy and can export services. [Native code](runtime.md#choose-execution-by-cost-and-lifetime)
   can crash BG3. Wasm guests have bounded memory and explicit imports.
5. Only a [developer session](evidence.md#one-workbench) opens the local Tools
   connection. Installed mods gain no workbench authority. Check live operation
   availability first. Investigate gaps with [Tadpole](../crates/tadpole/README.md)
   and [record the evidence](evidence.md#recording-a-finding) in Candlekeep.

## Contract boundaries

The design pages define requirements and acceptance checks. Consult the
linked usage guides for currently supported operations.

| Decision | Owner and invariant |
| --- | --- |
| Which writes survive? | [Game and Storage](installation.md#persistence-and-authority) separate profile settings, campaign preferences and exact published save revisions. |
| Who may act? | [Host dispatch](runtime.md#dispatch) checks side, phase, target, authority and generation. A ticket alone cannot confirm the effect. |
| What wins? | [Composition](runtime.md#composition-and-conflicts) separates package order, content edits, overlapping memory claims and player decisions. |
| Did a change arrive? | [InAPI delivery](runtime.md#inapi-event-delivery) defines reader continuity. [Presentation](runtime.md#interaction-and-diagnostics) requires independent observation. Never block game or render threads. |
| Can a binding be used? | [Candlekeep](evidence.md#three-different-claims) separates location, read and action evidence by build and renderer. [Live replacement](evidence.md#replace-one-generation) must account for outstanding work and recovery. |

## Workspace ownership

Start with a module in the crate that owns the behavior. Give it a separate crate when another independently built target needs it, or its dependencies, process or release boundary must stay isolated. Use Cargo features for optional integrations. A package boundary is independent of source layout.

Keep a separate executable only for a distinct audience or process. The SDK
depends on neither Host nor the launcher. Keep platform APIs out of portable
service types. Player binaries never link compilers, research tools or test
harnesses. Share contracts through `packages` and `session`.

| Component | Responsibility |
| --- | --- |
| `desktop`, `manager` | GPUI views, selection, input, status and accessibility in Desktop. Headless operations, CLI, profiles, layout, shortcuts, updates, diagnostics and progress in Manager. |
| `game` | Installation, AppContainer, private view, deployment, store and cloud, workers, leases, recovery, saves and incidents. |
| `packages` | Pure inspection, dependency and contract checks, ordered edits and portable decoding. Host revalidates artifacts from the resolved snapshot. |
| `session`, `sdk/capture` | Session identity, bounded IPC, shared OS primitives, frame contracts, transport and color conversion. One owner per producer. Keep encoding and reporting off render threads. |
| `media`, `vulkan-canary` | Private media DLL for launches without Host, shared resolution for play. Independent Vulkan capture layer. Keep DX11 capture with its presentation owner. |
| `host`, `overlay` | Host owns world and storage events, bindings, services, guest stores, composition, input and domain adapters. Keep developer endpoints small. Overlay renders embedded GPUI scenes and glyphs. |
| [SDK](../sdk/rust/lib.rs), [i18n](../crates/i18n/README.md) | SDK values, contexts, fields, checked entry points and services. Generate metadata off the frame path. Keep catalog reading, plurals, typed templates, game handles and export usable offline. Isolate formatter execution. |
| `binary` | PE, image identity and signatures without runtime, profile or database dependencies. |
| `workbench` | Developer sessions, console compilation, inspection and capture review. Leave packaging, validation and release commands with their owners. |
| `tadpole`, `candlekeep` | Independent Rust APIs and CLIs. Tadpole owns debugging, jobs, tracing, scans, analysis, decompilation and backend selection. Candlekeep owns symbol identity, image correspondence, revisions and claims. |
| `live-provider`, `qualification`, `path-probe` | Replays, fixtures, frame checks and trace comparisons. Replays cannot dispatch live effects. Keep decoders with data owners and run isolation and input probes without loading the tested subsystem. |

## Deliverables

- **Manager** bundles desktop, CLI, launch worker, player runtime, media, renderer support, and the optional GateKit Network Service executable. Verify operation on a machine without development dependencies.
- **Tools** deliver workbench, Tadpole, Candlekeep, the [portable research catalog](evidence.md#knowledge-and-index-storage), research backends, validators and export tools. Verify a fresh install offline, first without game files, then with a local image and an empty index cache. Ordinary Manager installation and play skip research indexing. Standalone CLI use remains possible. Select or provision the Rust toolchain separately from the player installation.
- **SDK** includes Rust declarations, build tooling, [template](../sdk/template/lib.rs) and [examples](../sdk/PROJECTS.md#first-build). Keep `first` and `second` as independent service peers. Use `guest` for Wasm and `binding-check` for native registration. Retain play clock, save and story probes, resource edits and translations as separate consumers. Keep research-only experiments outside release samples.
- **Tests** compare packaged inventories, headers, imports, tool availability, target dependency graphs and actual loaded modules. Audit embedded source strings, generated tests, build helpers, shaders and bundled interpreters as well as file extensions. Check [Tadpole's embedded Rust observer](../crates/tadpole/agent/src/lib.rs) and [ABI tests](../sdk/rust/tests/abi.rs) explicitly. Replace first-party executable fragments with Rust or obtain an individual exception under [AGENTS](../AGENTS.md#code-and-contracts).

## Integration checks

1. Reconcile knowledge sources and establish the portable SDK boundary. Verify that a private operation and an exported peer service build without Tools or launcher dependencies.
2. Separate player and research dependencies. Run a Rust guest, a catalog and a native observer together in a private profile. Verify that the package contains only declared dependencies.
3. Verify [new-source replacement](evidence.md#prove-a-new-source) and recovery with a native provider and two independent consumers.
4. Verify a clean player distribution without a compiler or writable research database. Include only the inputs required to run the selected packages.
