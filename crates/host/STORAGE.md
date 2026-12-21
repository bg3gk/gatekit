# World events and persistence

The [SDK contract](../../sdk/README.md#world-and-storage-events) separates
world observations, save transactions and personal records. Subscribe during
initialization to receive events across loads. Retire UI commands, handles
and outstanding edits for the departing generation on `WORLD_LEAVE`.
Each new `WORLD_ENTER` carries a fresh generation, even when the player
reloads the same slot. Treat it as local to this Host session.

## Local game on Steam 27290467

The [world provider](src/player/world.rs) uses the renderer identity
verified by Player. A [managed listener](src/player/world/listener.rs)
forwards the original client notification on the engine worker. A second
[observer](src/player/world/protocol.rs) handles save messages. Both
registrations use checked dispatch slots even with no active packages,
so a loaded save can retain unclaimed records. Neither registration needs an Osiris import.

The listener checks the original method, receiver table and worker thread.
The worker publishes a transition and remembers any intervening departure.
The SDL event thread checks the latest state before delivering input, even
when several transitions occurred between polls. It copies the relevant
client and server fields twice. A missing, changing or unsupported
observation withdraws the current world. Unchanged polls do not scan the
state machines. A worker or ownership change stops delivery. Teardown
restores only a slot still owned by GateKit.

Compatible native observers can share the module binding
`client.state.changed`, representation `client-state-x64-v1`, length 8.
Phase 1 identifies a client state notification. The epoch advances on
each dispatch to this listener. Gaps can occur at startup, while changing
bindings or when the bounded queue fills. Use the Host world callbacks
to identify a qualified local session.

### Qualify a world

Match the [image hashes](../session/fixtures/stock-bin-27290467.sha256)
and use the [Candlekeep checks](../candlekeep/data/runtime.md#save-and-world-identity)
for the selected renderer. Compare [developer events](DEVELOPER.md)
with the following conditions in a private session.

1. A client notification precedes entry to the new state. Check the state
   tables, machine back-references, IDs, active world flags and client
   storage. Only a Running client (18) and Running local server (13) can
   open a generation.
2. Pause (16) can replace the client state object. During a save the client
   can enter Save (21) while the server enters Save (14) on a different
   worker. Keep the generation only while the campaign and both world
   identities agree. Check the generation again after resuming play.
3. A client transition from 18 to 22 can begin a quickload or a return to
   the menu. A load invalidates the generation even when the world addresses
   survive or a save and load both finish between input polls. Check for one
   leave and expired tokens, then one new enter and a fresh input generation
   on re-entry. Track the equipment generation independently.

## Exact save revisions

On a disposable save copy, compare the slot, engine time and both UUIDs
with `meta.lsf` in the same archive. Use the [bounded reader](src/player/world/identity.rs)
to resolve `GameSessionID` and `GameID`. Require nonzero UUIDs and a
campaign key matching the active client. Persist the UUIDs. Numeric
string keys are local to the process.

- On New Game, the [campaign observer](src/player/visitor/campaign.rs)
  captures the generated session key and UUID on the creation path.
  Match both against the Running client before opening Campaign records
  and an empty Save. Check them again when the worker returns. Character
  creation and the first playable level can have separate generations.
  A new creation replaces the proof. Loading, serialization and loss of
  notifications invalidate it. An absent load alone cannot establish a
  new campaign.
- On load, match stages 0 and 3 to the unchanged source archive and the
  manager's loaded record. Require the manager to clear its loading flag
  and report success. The terminal message's success byte can be zero.
  The live GameID can differ from the archived GameID. Loading creates
  a new session whose GameID will appear in subsequent saves.
- On a level change, retire the old world and retain its committed frames
  and Campaign store privately. Require an idle transaction, healthy
  notifications and a new qualified Running world with the same live
  GameID and GameSessionID. Compare the interned keys and the resolved
  UUIDs. A load or a new campaign discards the transfer. Never search for
  a substitute archive by GameID or campaign.
- On save, stage 0 may have zero time. Match the stage 1 serialized revision
  to stage 3 and require success from the message and manager, with the
  saving flag cleared. Immediately after completion, check the newly
  appended index entry's slot, time, keys and success byte. A reconstructed
  index can lack that byte. The manager's loaded record can still name
  the old slot. Never use it as a save destination.
- The native binding `client.save.message` uses representation
  `client-save-x64-v1`, length 8. Observer phases 1 through 6 represent
  load start, load completion, save start, serialization, save completion
  and rejection. These copied notices are diagnostic. They never authorize
  package writes.

The [runtime bridge](src/player/storage/session/live.rs) uses a bounded
queue. A worker [opens the LSV read-only](../session/src/saves.rs),
checks file identity across the operation, decodes `meta.lsf` and hashes
the archive. It can verify the archive during loading. It waits for
permission from the SDL owner before opening any package snapshot. A
replacement world invalidates pending work. The SDL owner rechecks
the same client, server and loaded record before delivering `WORLD_ENTER`.
While a read is outstanding, the game can draw frames without that new
generation. Keep unverified preferences temporary. A precise `GameSessionID`
supplies `CAMPAIGN`. Read the GateKit region of Globals.lsf in that same LSV.
The [GKSV codec](../packages/src/storage/mod.rs) validates the complete envelope
before exposing any records. A missing region represents an empty set.
Corrupt or unsupported contents make Save unavailable. Never replace an
opaque record when its owner has no exact declaration for it.

During BEFORE_SAVE each registered owner may stage its own changes.
Keep unmodified frames byte for byte. Capture activation separately from
the record owners. A positive AFTER_SAVE requires the engine transaction,
archive identity and exact staged payload to agree. The visitor must copy
the staged data into the engine's save. Staging alone cannot confirm
publication. Treat an absent confirmation as unknown.

Read the ordered [module descriptors](src/player/visitor/modules.rs) from
the borrowed Globals visitor on each supported renderer. Match them with
the [module table](../session/src/saves/modules.rs) from the same revision's
meta.lsf by UUID and Version64. An earlier save, modsettings.lsx and the
launch plan cannot establish current engine activation. Missing declarations,
invalid metadata and an explicitly empty table are distinct. Attach a
digest only for a unique deployed source with the same UUID and Version64.
Keep the digest unknown for an ambiguous or missing source.

Package options identify optional operations by name and ABI generation.
Record the selected provider ID only when the route resolved and the
provider initialized. Otherwise record `unavailable`. This describes
the route at activation. It cannot establish whether a mod invoked an
operation. The stopped profile preview compares against eligible providers
before initialization. Keep diagnostics, source paths and private settings
out of these options.

At save stage 0 the protocol listener starts the archive worker's check
in parallel with record preparation. The worker verifies an empty destination or
[protects the previous LSV](../session/src/saves/protection.rs) under the
profile's private Player state. The visitor needs confirmation for that
stage 0 notice and slot. The game thread never waits for the copy. A late
confirmation cannot authorize another visit, even for the same slot. If
protection is unavailable at the visit, Host refuses serialization. A verified
publication releases only its own backup. Failure or interrupted publication
can leave an earlier revision available for recovery.

With the game closed, run `gatekit saves recover` to list retained archive
digests. Use `gatekit saves recover --revision <sha256>` to verify and import
one into a separate recovery slot. This keeps the retained copy and leaves
the live slot and personal records untouched. A different existing file in
the recovery slot prevents the import.

Archives above 1 GiB, metadata above 16 MiB and combined package records
above 16 MiB are unavailable. Each record has a 256 KiB payload limit.
A missing or changed source never selects a newer save in the campaign.

## Personal records

Profile and Campaign use private files under the selected Player state.
Profile opens at startup. The verified load worker opens Campaign by
canonical GameSessionID. The [publication worker](src/player/storage/personal.rs)
checks the original bytes again before atomically replacing a file on
its own volume. Links, unreadable data and external edits block replacement.
The storage ticket reports the worker result. A pending write does not
change the committed view. Keep Save data out of personal files.

## Authority and limits

Check the local server method and its table against the selected image,
then check the running or saving phase pair and world identities. For
split screen, compare the client count and `GetUserCount` before a local
invitation, while pending, after acceptance and after disconnection.
Check the server independently. The `multiplayer_host` field depends on
both the count and the server check. A false value cannot identify a
remote guest.

These checks qualify local storage for a world. They grant no authority
over an individual player or a networked simulation. Test guest transitions, revocation and reconnect. A guest
cannot edit Save or claim a verified local Campaign through these callbacks.

## Inspect and restore a slot

Stop the profile before inspection. Here `Study` is the profile name and
`Slot` is the exact folder name under Story.

~~~text
gatekit -p Study --json saves inspect "Slot"
gatekit -p Study --json saves storage profile
gatekit -p Study --json saves storage campaign --slot "Slot"
gatekit -p Study --json saves storage save --slot "Slot" --owner gatekit/play-clock --key elapsed
gatekit -p Study --json saves restore "Slot"
gatekit -p Study --json saves restore "Slot" --new Restored --backup --apply
~~~

Inspection reports module requirements, world identity, Story size and
digest, observed fields, the activation snapshot and retained records
separately. A reference does not identify its provider. Story names are literal matches in the byte stream. They cannot prove quest state. Use a snapshot's archive SHA-256 with
`--revision` on apply to reject a slot overwritten after preview.

The snapshot's `physical` list records active package, module and import
positions in content order. For a GKM with a native projection, it also
records the archive SHA-256. A change to the native header can alter
priority or mapping while leaving the logical resource build unchanged.
A standalone override PAK without module
metadata is identified by its SHA-256, so renaming it preserves identity.
Multi-file imports include their relative paths. Generated conflict PAKs
are rebuilt from the selected inputs. Check `same_physical_order` in
the inspection differences. A missing observation differs from an empty
queue. Missing, changed or ambiguous inputs make restoration partial.
External overrides and loader bundles require separate review.

Restoration previews by default. Review missing packages, different
builds and variants, stale decisions and ambiguous module IDs. Apply
changes only the compatible subset. Omit `--new` for the current profile.
A new profile receives the installed mods and the chosen slot. Its own
personal records remain separate. The backup option exports a verified
copy inside the source profile. Keep it before attempting to continue
without Host, as saving can discard GateKit records. Restoring packages
cannot guarantee recovery of objects already lost.

## Verify persistence

Build [Storage Counts](../../sdk/examples/storage-counts/README.md).
Set `GATEKIT_STORAGE_COUNTS` to the absolute directory containing its
verified manifest, index and release DLL. The fixture loads the DLL through
Host. It checks A/B/A with an intervening second campaign, using synthetic
world transitions and real personal publications. It does not run BG3.

~~~text
cargo test --locked --offline -p gatekit-host --lib -- --ignored storage_counts_loads
cargo test --locked --offline --release -p gatekit-packages --lib -- --ignored --nocapture staged_envelope_cost
~~~

The second command measures preparation and final serialization separately
with 15 module declarations. It excludes file I/O, game calls and the cost
of constructing individual records.

Use the [independent SDK probe](../../sdk/examples/save-probe/README.md)
to check actual restoration across F5, F8 and process restart. Repeat
overwrite, cancellation, deletion and branch copies separately. An engine
notification alone cannot establish persistence.

For a consumer without bindings, build and validate
[Play Clock](../../sdk/README.md#world-and-storage-events) from the SDK.
Set `GATEKIT_PLAY_CLOCK` to the absolute directory containing the manifest
and release DLL. The fixture loads it through Host and checks a successful
save, a cancellation, a guest visit, restoration and an unknown section.

Run the Windows fixtures from the workspace root with the pinned toolchain.

```text
cargo test --locked --offline -p gatekit-host --lib -- player::storage player::world
cargo test --locked --offline -p gatekit-host --lib -- --ignored play_clock_follows
cargo test --locked --offline -p gatekit-game --lib -- content::tests::exact_save_revision
```

For the static check set `GATEKIT_ORIGINAL_BIN` to the absolute directory
of the two stock executables. For the archive check set `GATEKIT_TEST_SAVE`
to the selected copy in its isolated Story folder and
`GATEKIT_TEST_SAVE_SHA256` to its independently verified SHA-256.

```text
cargo test --locked --offline -p gatekit-host --lib -- --ignored --exact player::world::tests::verified_state_tables_and_dispatch_slots
cargo test --locked --offline -p gatekit-game --lib -- --ignored --exact content::save_checks::save_revision_identity --nocapture
```
