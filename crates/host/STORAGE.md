# World events and persistence

The [SDK contract](../../sdk/README.md#world-and-storage-events) separates
world observations, save transactions and guest preferences. Subscribe during
initialization to receive events across loads. Retire UI commands, handles
and outstanding edits for the departing generation on `WORLD_LEAVE`.
Each new `WORLD_ENTER` carries a fresh generation, even when the player
reloads the same slot. Treat it as local to this Host session.

## Local game on Steam 27290467

The [world provider](src/player/world.rs) uses the renderer identity
verified by Player. A [managed listener](src/player/world/listener.rs)
forwards the original client notification on the engine worker. A second
[observer](src/player/world/protocol.rs) handles save messages. Both
registrations use checked dispatch slots in sessions with executable
packages, developer mode or an existing snapshot directory. The last
case lets a profile with all packages disabled preserve unclaimed data
when GateKit is running. Neither registration needs an Osiris import.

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

- On load, match stages 0 and 3 to the unchanged source archive and the
  manager's loaded record. Require the manager to clear its loading flag
  and report success. The terminal message's success byte can be zero.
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
queue. A worker [opens the LSV read-only](../game/src/content/saves.rs),
checks file identity across the operation, decodes `meta.lsf` and hashes
the archive. It can verify the archive during loading. It waits for
permission from the SDL owner before opening any package snapshot. A
replacement world invalidates pending work. The SDL owner rechecks
the same client, server and loaded record before delivering `WORLD_ENTER`.
While a read is outstanding, the game can draw frames without that new
generation. Keep unverified preferences temporary. A precise `GameSessionID`
supplies `CAMPAIGN`. A positive `AFTER_SAVE` also requires publication of
the [snapshot](src/player/storage/revisions.rs) under `Snapshots` in the
selected Player state. A record binds slot, campaign, `GameID`, engine
time and archive SHA-256. A second writer cannot overwrite the record.
Archives above 1 GiB, metadata above 16 MiB and combined package records
above 16 MiB are unavailable. Package sections retain their 256 KiB limit.
An unrecognized schema stays opaque. A missing or changed source never
selects a newer save in the campaign.

## Interrupted writes

Host flushes a private sibling file before publishing it on the same
volume. A snapshot revision never replaces an existing revision. Readers
ignore temporary files. A guest cache update checks the digest of the
previously accepted cache again before replacement. External edits,
unrecognized data, links and another writer prevent replacement.
An explicit reset can remove a damaged cache when its header identifies
the package. A partial staging header cannot prove ownership. Host leaves
such a file untouched and uses a fresh temporary name.

## Authority and limits

Check the local server method and its table against the selected image,
then check the running or saving phase pair and world identities. For
split screen, compare the client count and `GetUserCount` before a local
invitation, while pending, after acceptance and after disconnection.
Check the server independently. The `multiplayer_host` field depends on
both the count and the server check. A false value cannot identify a
remote guest.

These checks qualify local storage for a world. They grant no authority
over an individual player or a networked simulation. Use fixtures to test
guest storage, revocation and reconnect. The BG3 adapter does not advertise
`CAN_GUEST`.

## Verify persistence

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
