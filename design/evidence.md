# Research and live development

Use [InAPI](../sdk/INAPI.md) for supported operations. The [architecture](architecture.md) separates research from play. These requirements
cover the path from an unsupported observation to a verified binding and
the conditions for changing code in a running [Host](runtime.md).

## Research and bindings

A researcher can try an observation in a private Rust function without
publishing, creating a provider crate or registering a second database.

### Work in the selected world

Query Candlekeep, then select an actor, surface, model or event in the Rust console.

Keep a one-shot watch until a match, cancellation or scope exit. Compare with an unchanged actor using the same template. If the model was replaced, report both identities. Never follow a reused address or assume two cameras share a visual.

Investigate missing fields and events in the [live workbench](#live-development).
Test a local Rust adapter against bounded observations. Record side, lifetime
and control results. Capture process identity, fingerprints, timing and
evidence references automatically.

### Three different claims

| Claim | Evidence needed | Example of a failure |
| --- | --- | --- |
| Location | Exact image, module, range, method and supporting observation | The same name matches two routines. |
| Read | Valid representation, object identity and lifetime, thread, phase and a control | The model belongs to the inventory copy. |
| Action | Calling convention or write semantics, preconditions, authority, observed effect and release behavior | The field changes but a later pose update overwrites it. |

For example, the [world adapter](../crates/host/src/player/world.rs) selects a layout for the executable and checks the authority table and method against that image. A symbol lookup cannot decide whether the current client is the local authority. If a patch changes only the method, retain independent observations and suspend the dependent action.

A valid read can survive withdrawal of an action. An inferred [cross-image match](../crates/candlekeep/README.md#correspondence-between-executables) is a lead. Recheck affected claims on each advertised build and renderer. Keep competing interpretations and negative results. An observation with missing coverage cannot establish absence.

### Recording a finding

Record the subject, observation, repeatable check and limits. Tools fill in identities and provenance. One observation can support many symbols. Record it once and link each conclusion to it. Repeating the same submission adds no revision. Preserve new evidence, disagreements and corrections.

> **Dialogue answer text.** Preserve inline formatting and distinguish the body from numbering and skill labels. Text alone cannot identify the dialogue node.

No test, trace or screenshot is required per symbol, field or instruction. Test behavior such as selecting the right actor or restoring an override. Keep a small fixture when it captures a failure that would otherwise be hard to reproduce. A note about a location cannot establish that an action works.

See [Candlekeep’s example](../crates/candlekeep/README.md#record-a-finding)
for a location note and [operation records](../crates/candlekeep/README.md#read-observations-and-reviews)
for separate read and action claims. Include build, image, module, renderer,
operation, provenance, evidence digest and revision.

### One knowledge store

The [native SDK](../sdk/PLUGINS.md#engine-providers) accepts a package's own bindings.

[Candlekeep](../crates/candlekeep/src/schema.sql) stores [operation-specific evidence](../crates/candlekeep/src/research.sql) alongside symbol records. Preserve stable subject identity across renames, aliases, types, fields, globals and cross-image correspondences. A local symbol number, display name or address is insufficient as a portable key.

The workbench can compute the digest from the note and its context. Keep the distinction between candidate, fixture, verified and stale. Record withdrawals against the expected evidence revision. Never let a delayed review invalidate a newer result. Readers resolve one consistent revision.

**Migration checks before retiring a source**

1. Inventory the source, including manual bindings, layouts, build tables, tests and pending observations. Preserve source identities and explicit exclusions. Verify imported mappings before relying on them.
2. Follow [Candlekeep reconciliation](../crates/candlekeep/README.md#reconcile-evidence) including committed journal data. Reconcile every entry in the revision feed against its source, including changes to older symbols. Compare a portable export and a fresh reconstruction by identity, facts, source digests, links and revision history. Exercise ambiguous aliases, contradictory claims, stale actions with valid reads and both renderers. A row count alone cannot show fidelity.
3. Route research consumers to Candlekeep. Move profile-owned save and module observations behind [profile storage](installation.md#persistence-and-authority). Keep private evidence at its owner and reference it by digest and scope. Check historical receipts and report unresolved references before removing any original. Follow the [finding documentation rules](../AGENTS.md#bg3-research).

A player package contains only the immutable binding data needed by its operations, generated from the selected revision or supplied by the author. No writable catalog, researcher installation or global approval is required to use a private binding.

### Knowledge and index storage

| Data | Lifecycle |
| --- | --- |
| Reviewed names, comments, layouts, bindings, evidence and their history | Keep for every covered build, regardless of size, age or current use. Version shareable records in Git as stable text files under `crates/candlekeep/data` alongside the [catalog](../crates/candlekeep/data/catalog.jsonl). Keep edits local to the affected records. Keep private findings with their owner. |
| Working SQLite catalog | Local. Restore shared records without BG3 or any cache. Merge updates by stable identity and revision, preserving local work and surfacing conflicts. Keep unpublished changes until reconciled. |
| Function fingerprints, lookup indexes and speculative matches | Separate, bounded local cache outside Git and release packages. Evict only reproducible entries. |

On a new machine the workbench loads the catalog and automatically indexes each selected local image on first use. Reuse a complete index keyed by image SHA-256 and algorithm version. Build off the game thread and publish atomically. Rebuilding or deleting a cache must leave knowledge, revisions, manual bindings and exclusions unchanged. Automated matches remain suggestions until reviewed.

If an old image is unavailable, keep its known facts readable and report which comparisons are unavailable. Before discarding its last index, preserve any unique evidence needed for reviewed correspondences. A newer executable cannot reproduce an older image's index.

### From a finding to Rust

Reject ambiguous bindings. Typed decoding still needs a checked implementation. A portable descriptor cannot prove an arbitrary pointer is live. A new local adapter may supply its own descriptor instead of a catalog export. Unverified observations remain development results. A released managed operation checks the supported image and live conditions independently.

**Provider is a role.** The function supplying a live operation checks the actual module and object, handles native layout and ownership, and returns a value or submits an effect. A small binding can express these choices directly. Use a dedicated adapter when several sites, phases or renderers jointly implement one operation. A pure computation needs none.

**Managed by default.** Infer owner, image, registration lifetime and generation from the context. Supply only facts the system cannot infer, such as a valid sampling phase or restoration rule. Host checks physical claims, delivers shared observations and accounts for release. The [session table](../crates/host/src/contracts.rs) is transient. It serves a different purpose from evidence storage.

**Direct when necessary.** A native mod can implement a private operation outside the managed binding API without changing GateKit. Keep unsafe code at the smallest boundary. The author owns thread affinity, validation, coordination, teardown and failure handling. Report unknown ownership or cleanup honestly. Host cannot arbitrate invisible writes, undo arbitrary native code or promise its safe unload. Ordinary mods receive no developer channel through this route.

## Live development

Add a previously unknown native operation, try it, revise it and remove it while BG3 stays in the same world. Keep a small resident Host responsible for session identity, dispatch gates, generation ownership, retirement and recovery. Gameplay adapters and mod policy belong outside that permanent boundary.

### One workbench

`--develop` enables an asynchronous local connection for the selected profile. Use this spelling throughout the CLI, launch settings and tools. Without it, leave the research endpoint closed. Only the developer context receives tool access. Enabling it does not give installed mods control of the workbench. The in-game console, inspector, CLI and editor use the same Rust operations. Bind the connection to profile identity, process handle and creation time, session, world generation, image and renderer. Reconnecting a tool revalidates the session. Old requests cannot follow a reused PID or a new world.

| Inside the game | Outside the game |
| --- | --- |
| Select an instance, mark an event, borrow a live object briefly, copy a snapshot, apply an accepted change | Compile Rust, index evidence, compare captures, run analysis and prepare replacements |
| Inspect jobs and results, cancel, retry with a new selection, propose a finding | Own tool lifetimes, storage, transport limits, cancellation and cleanup reports |

Expose the **full installed tool surface** through the developer SDK. Derive discovery, help and checked calls from [Tadpole's operation catalog](../crates/tadpole/api.json) and [Candlekeep's Rust API](../crates/candlekeep/README.md#automation-and-the-rust-api). Preserve access to new or specialized operations through versioned requests while conveniences catch up. Check parity against the actual catalogs. Include image analysis, watches, traces, decompilation, comparisons, changes, evidence review and revision feeds. Stream or page large outputs. Report missing optional backends and support attaching them later.

Console Rust runs in a bounded guest or a Tools task with a session handle.

### From one command to a large mod

- Dispatch built-in inspection commands and existing functions immediately. Compile new expressions, functions and event handlers in a warm incremental Rust workspace. Preserve owned values and definitions across submissions without replaying initializers. Stage state and managed effects until the submission succeeds. A direct native action may already have changed the world. Event handlers use the same activation rules as mods.
- Retain selections, history and snapshots with their original identities. Invalidate live handles when the relevant generation changes. A saved snapshot can still explain an earlier frame.
- Start with an ordinary Cargo project. Prebuild SDK dependencies. Key caches by target, compiler, flags, features and dependency inputs. Use low optimization during iteration and optimize for release. Offer independent reload units along feature boundaries when measured rebuild costs justify them. Measure single-file changes, shared interfaces and full rebuilds in projects of 100 and 200 files.
- Rebuild the dependency closure of the edit. A changed shared type, macro or contract may invalidate many consumers. Stage them together or report precisely which consumer blocks publication. A change to an unrelated settings panel must leave combat subscriptions alone. Keep the world and the other side's state alive even when one client module resets.

A developer can name a package or ask the workbench to track its Cargo inputs. Both paths submit the same transaction. Subscribe before switching so a synchronous first fit cannot be missed. Resolve `reload` only on commit. A rejected edit returns an error. Expire the wait on cancellation, overflow or target replacement.

Compare the first fit for the committed revision with a baseline for the same item.

### Replace one generation

The [current reload protocol](../crates/host/RELOAD.md#reload-in-the-running-profile) supplies the starting point. Extend the transaction to registrations, contracts, native adapters and state.

| Step | Required behavior |
| --- | --- |
| Prepare | Build a candidate in a distinct artifact. Validate imports, image, layout, resource claims, state schema and budgets. Probe on copies with gameplay writes disabled. Keep A live. |
| Quiesce | At the owning boundary close admission to affected A callbacks. Drain or invalidate outstanding work, including deferred UI, worker and GPU completions. Progress asynchronously. Keep unrelated operations running. |
| Commit | Recheck dependencies and object generations. Transfer owned state explicitly, attach new resources and publish the complete B dispatch table once. A failed preparation leaves A intact. Roll back partial attachment before resuming A. |
| Retire | Revoke A handles and leases. Release only resources still owned by A. Account separately for stopped delivery, released resources and actual library unload. |
| Recover | If restoration is uncertain, quarantine the affected operation, explain the outstanding resource and require a restart when safe progress cannot be established. Never replay an uncertain side effect. |

For stateful edits export owned values at an agreed boundary, validate against the candidate and import before publication. Detect changes since a snapshot. Recopy or reject stale state. On incompatibility retain A and offer an explicit reset of that unit. A new revision cannot silently inherit an old pointer, callback or task.

### What can be reversed?

| Edit | Unit of recovery |
| --- | --- |
| Change a Rust function | The edited unit and any consumers whose contract changed. Check the new revision with a real request. A successful build alone proves nothing about delivery. |
| Change a material, texture or mesh | A live preview where a verified adapter exists. Pin the original resource and dependent views, validate the entire edit, publish at the render boundary and retain a checked baseline. Confirm apply and restore on decoded frames. An archive override alone cannot update an already resident resource. |
| Change an engine interaction | The owned callback, registration and reversible state. An irreversible game action remains part of the world even after removing the code. |

### New native code

The resident side owns stable entry points and counts in-flight calls **before** consulting a replaceable target. Serialize admission and closure. A callback that requests its own retirement must return before draining can finish. Never let the engine retain a function in an unloadable image. A new source attaches at a verified lifecycle point using a resident relay, even when no consumer existed at startup. If no suitable attachment phase is reachable, report that limitation.

Use an existing relay only for a matching native signature and phase. When a new signature is necessary, the developer can build a small Rust adapter with its own entry point and load it into the current process. Keep that entry stable while swapping its implementation behind the gate. Share it across compatible listeners. Retire the adapter itself only when BG3 can no longer enter it. Keep any still-reachable entry pinned and include it in the session budget.

Build native candidates side by side. Keep initialization outside [the loader lock](https://learn.microsoft.com/en-us/windows/win32/dlls/dynamic-link-library-best-practices). Unload only after every callback, task, thread, allocation, destructor and foreign reference into the image has retired. Pin doubtful images, bound retained generations and bytes, and stop admitting new versions before exhaustion. Unlimited DLL accumulation fails the long-session goal. Direct native code can crash before rollback. A fundamental Host change may require relaunch. Disconnecting Tools leaves the last committed mod revision running. Drop temporary research leases, report uncertain cleanup and allow a fresh coordinator to inspect the remaining state.

### Prove a new source

Start without the target observation. Add a source after world entry, confirm a previously unavailable event on an independent control and change its logic. Reject a bad candidate. Publish a good one. Confirm exactly one answer per event, reject stale work, detach and verify the baseline and other listeners. Record process, world, level and save continuity throughout. A new consumer of an existing raw event cannot pass this test.

Repeat across a long session. Include replacements during dispatch, tool disconnect, cancellation, partial failure and a held native reference. Measure cold and warm compile, preparation, first game callback, observed effect, frame impact, retained bytes and failed recoveries separately. Time to a requested screenshot bounds when the change became visible.

Track the **90% hot-work goal** on a declared mix of distinct author tasks, investigations and new engine operations. Report each group, unsupported cases, game restarts, level transitions and save reloads separately. Repeated edits to one rule count as stress samples. They cannot inflate coverage.
