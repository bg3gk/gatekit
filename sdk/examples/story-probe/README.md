# Story Probe

Run this private native probe in [developer sessions](../../../crates/host/DEVELOPER.md)
on Steam build 27290467. The default build observes Osiris mappings and
events and samples the local hero. Optional features can equip items,
create a temporary actor, move characters or request dialogues.
`volo-rehearsal` can also change global story flags.

**Use a disposable save copy in an isolated single-player profile.**
Verify the copy's SHA-256 and quickload destination before starting.
Keep autosaves off and never save an experiment. Restore the copy after
a partial result. A missing receipt, stale identity or timeout leaves
the outcome unknown. Never repeat a grant, movement or story request.

## Build and isolate

The [provider](Cargo.toml) and [offline verifier](catalog/Cargo.toml)
have separate workspaces and lockfiles. Build from a GateKit checkout.
Set `CARGO_TARGET_DIR` to a fresh absolute output directory. Keep
journals and observations in a separate research directory.

~~~text
cargo fmt --check --manifest-path sdk/examples/story-probe/Cargo.toml
cargo clippy --locked --offline --manifest-path sdk/examples/story-probe/Cargo.toml --all-targets -- -D warnings
cargo test --locked --offline --manifest-path sdk/examples/story-probe/Cargo.toml
cargo build --release --locked --offline --manifest-path sdk/examples/story-probe/Cargo.toml
cargo test --locked --offline --manifest-path sdk/examples/story-probe/catalog/Cargo.toml
cargo build --release --locked --offline --manifest-path sdk/examples/story-probe/catalog/Cargo.toml
cargo build --release --locked --offline -p gatekit-session --features packages,cli --bin gatekit-validate
~~~

For a variant add `--features FEATURE` to the provider's test, build and
Clippy commands before any `--`. Select one top-level feature at a time.
`equipment` is an internal dependency. Combining plans can prevent startup.

Create an empty `Example_StoryProbe` folder. Copy [manifest.toml](manifest.toml)
and the release `story_probe.dll` there, naming the DLL `Example_StoryProbe.dll`.
Add the release directory to the current shell's search path or use
absolute executable paths. Run the following commands from the folder's
parent. Replace `Lab` with the selected private profile.

~~~text
gatekit-validate --pack Example_StoryProbe Example_StoryProbe-1.0.0.zip
gatekit-validate Example_StoryProbe-1.0.0.zip
gatekit -p Lab packages install Example_StoryProbe-1.0.0.zip
gatekit -p Lab packages enable example/story-probe
gatekit -p Lab --json run --renderer vulkan --develop --inactive --mute --continue
gatekit -p Lab --json status
~~~

Use `--continue` only when it selects the verified copy. Choose `--menu`
for required in-game module review. Compare with a disabled-package
control and repeat separately on `--renderer dx11`. After each run,
request `gatekit -p Lab stop`, verify actual process exit, inspect Host
cleanup and compare the LSV hash. Disable the package after testing.

To replace a build of the same version while the profile is stopped, use
the following command in place of `packages install`.

~~~text
gatekit -p Lab packages redeploy example/story-probe --from Example_StoryProbe-1.0.0.zip
~~~

Activation errors distinguish ABI (1), launch, route or binary identity
(2), import or call site (3), duplicate initialization (4), registration
(5), trapped panic (6) and incompatible experiments or Host capabilities (7).

## Read a launch

Find `GameView/Workspace/GateKit/Player/Mods/example/story-probe/plugin.log`
in the selected profile. Match the `armed` record and
[image hashes](../../../crates/session/fixtures/stock-bin-27290467.sha256)
to independent launch data. Pass the following keys in order.

~~~text
story-catalog export DIRECTORY IMAGE TOKEN PROFILE PIN PID BORN
story-catalog MODE LOG IMAGE TOKEN PROFILE PIN PID BORN
~~~

`IMAGE` is `bg3.exe` or `bg3_dx11.exe`. Use the 32-digit hexadecimal
Player token, profile ID, 64-digit package content SHA-256, decimal PID
and exact decimal process creation FILETIME. The Manager run label is
separate. `LOG` accepts the exported JSONL or the directory containing
the journal. Directory input joins `plugin.previous.log` and `plugin.log`
when necessary. Require a matching launch and consecutive complete
records within 1 MiB. Check `reload_observed` and `observed_shutdown`
separately. A final record alone cannot confirm exit.

The provider reserves exclusive eight-byte [bindings](../../rust/bindings.rs)
for `COsiris::GetFunctionMappings` and `COsiris::Event`. Deferred work
also uses `ResetEventParaScratch` after the original returns. Confirm
the renderer, loaded DLL, original export, call site, protection and
owner. Forward the original once. Restore only a slot still owned by
the provider. See [story dispatch](../../../crates/candlekeep/data/runtime.md#story-dispatch).

- Each mapping invalidates its predecessor, including on failure.
  Check name, handle, arity, tags, owner and mapping thread while the
  row is valid. Intermediate `loading_mappings` can precede one gameplay
  start. Host worlds and story mappings have independent counters.
- Event observations precede the original call. Up to eight samples per
  event and generation enter a queue of 128 owned records. Inspect
  `busy`, `stale`, `queue_full` and `closed` drops. `notify_deferred`
  leaves the record queued. Neither silence nor dispatch proves an effect.
- For `LevelGameplayStarted` require the exact two arguments, zero
  editor flag, matching thread and a zero result. Recheck owner, server,
  world, story data, adapter, registry and allocator before each query
  and after the sample. Accept one user, a host identifier ending in a
  nonzero UUID, `IsPlayer = 1`, a nonempty region and finite coordinates.
  The selected client actor may differ from this host.
- Copy borrowed outputs immediately. The [query adapter](src/queries.rs)
  restores owned arguments and unlinks each node before destruction,
  including after a failed query. See [descriptor ownership](../../../crates/candlekeep/data/runtime.md#osiris-descriptors).
  A declined result cannot stand in for zero or absence.

### Send one action

Use the [developer channel](../../../crates/host/DEVELOPER.md#run-a-package-experiment)
for builds that accept selectors. Discover the target first.

~~~jsonl
{"op":"call","name":"run","args":["example/story-probe"]}
{"op":"results"}
~~~

Match the session, package ID, revision, package generation and local world.
Call `run` again with the complete returned target object and the numeric
selector as its two arguments. Check the ticket and `results` for delivery,
then replay the provider journal for completion. A request has one
opportunity at a qualified scratch reset and expires after ten seconds.
Wait for the required observation before proceeding. End the experiment
on withdrawal, refusal, a changed world or an incomplete step.

## Basic Level equipment

Start with the [Basic Level fixture](fixtures/basic-level.json).
Run `story-catalog audit <BG3 Data>` against the original game files.
Compare the pinned non-Honour banks, file digests, [17 templates](src/kit.rs),
inherited stats, GR2 assets and stock material. `scroll_sets` groups the
scrolls by spell school. The audit rejects relevant patch overrides. Check actual ownership,
equipment slots and rendered geometry in the session.

Use the `inventory` feature and replay mode for the read-only control.
The first mapping must match the player, region and signatures.
Require `host.inventory.completed` separately from `host.completed`,
all 17 counts and the original Dagger and Revivify instances. For each
positive count the provider checks one representative, its template
and top-level owner. Stack members and nested bag placement remain unresolved.

| Feature | Replay mode | Expected slots in order |
| --- | --- | --- |
| `shield-experiment` | `shield` | Melee Offhand Weapon |
| `crossbows` | `crossbows` | Ranged Main Weapon, Ranged Offhand Weapon |
| `shield-and-crossbows` | `shield-and-crossbows` | Both ranged slots, then Melee Offhand Weapon |

These builds start automatically on a matching first inventory. Before
each `TemplateAddTo` require a zero count. Match `TemplateAddedTo` to
the template and holder, then verify count one, instance and owner
before `Equip`. Match `Equipped` and check the exact instance with
`GetEquippedItem`. Only a matching event advances a pending command.
Events can arrive inside a call. Require distinct ordinary and +1 hand
crossbows and recheck both after the shield. The engine selects the slots.
Compare actual transforms and frames separately.

### Scroll sets

Build with `scrolls`. Use a fresh process per selector. Require `scrolls-ready` in world 1, local control and closed
menus. Each group keeps the original Revivify.

| Selector | Add once each | Spell schools |
| --- | --- | --- |
| 1 | Fireball, Ray of Sickness, Feather Fall | Evocation, Necromancy, Transmutation |
| 2 | Mage Armour, Grease, Detect Thoughts | Abjuration, Conjuration, Divination |
| 3 | Charm Person, Invisibility | Enchantment, Illusion |

Verify `scrolls-added` before changing inventory. Require distinct owned
instances, one per added template. Quickload the original copy,
replay `scrolls` and require the original inventory, `restored = true`,
`ready = false` and removal of the added items.

### Temporary actor

Use the `staging` feature and replay mode first. Verify the controlled
host and a finite safe candidate
within four horizontal units of the search origin. `actor-experiment`
automatically requests one temporary `CreateAt`. Match the returned UUID
to `EnteredLevel` and the private `EntityEvent` marker. Require `Verifying`
for template, stage, level and placement. Quickload and use `actor` replay
to check `Restored` with `Exists = 0` for that UUID. This establishes
absence in the restored world only.

### Two actors with the same dagger template

Use `paired-daggers` and check `daggers-ready`. The hero must already
hold the original Dagger in the melee main hand. Issue selector 1 once.
Verify the temporary actor as above and require a distinct, uncontrolled
non-player character. Match the new Dagger's grant and equip events to
that actor. Require `daggers-equipped` and two distinct item UUIDs with
the same template. Compare active sets and attachments with the
[paired gear observer](../../../crates/tadpole/examples/paired_gear.md).
After quickload use `daggers` to check absence of both temporary UUIDs
and restoration of the hero's inventory and equipped Dagger.

## Scenes and the tutorial

~~~text
story-catalog scene SAVE
story-catalog actors DATA
story-catalog campaign DATA
cargo run --offline --locked -p gatekit-tadpole --example portrait_trace -- snapshot SAVE
~~~

Supply the LSV copy for `SAVE`. Compare the campaign, party and digest.
In a one-member party use `members[owner].actor_uuid` from the portrait
snapshot for the gameplay UUID. Compare it with `GetHostCharacter`.
A composition owner, template or portrait alone cannot select a player.

Use `dialogue` to inspect Basic Level (`dialogue` replay) or
`TUT_Avernus_C` (`tutorial` replay). For tutorial modes append the
independently verified host UUID after `BORN`. This also applies to
`staging` on the nautiloid and to `guide`, `entry-ready` and `entry`.

- Verify existence, character type, template and stage before reading
  region or position. Check `QRY_StartDialog/3` and its definition against
  the current nodes and identity adapter. A missing `shape_match` leaves
  the question open. A matching shape grants no permission to call it.
- Use `guide-check` with the [nautiloid fixture](fixtures/nautiloid.json).
  Replay `guide` and require a living, mobile local player outside combat,
  forced turn-based mode and the trigger. Check the candidate is inside.
  Eligibility cannot establish that the one-shot story guard is unused.
- For `guide-entry` verify `entry-ready`, position, control and speaker
  availability. Selector 1 requests `TeleportToPosition` for the hero
  alone. Match `EnteredTrigger`, `DialogStarted`, `DialogActorJoined` and
  `DialogEnded` to the hero, trigger, resource and instance. Confirm
  trigger membership and actual movement separately. After quickload,
  verify `entry` and check the original position, control and release.
  A restored world can follow an interrupted dialogue.

### Story query entry

For an existing Tadpole observation, join the single pre-call hit and its
marker to the `entry-ready` report and mapping thread.

~~~text
story-catalog query HIT MARKER PREFLIGHT THREAD
~~~

Verify launch identity independently. Inspect `mapping_thread_in_preflight`,
`links_complete`, `coverage_complete` and `stack_complete` separately.
The [verifier](catalog/src/replay/query.rs) follows only captured links.
Never infer a list stride or follow a borrowed pointer after resume.
See [Osiris query conversion](../../../crates/candlekeep/data/runtime.md#osiris-query-conversion).
A pre-call record cannot establish the return value or a dialogue start.

## Volo

~~~text
story-catalog volo DATA
story-catalog volo-route DATA
story-catalog answers DATA
~~~

Check the two stock dialogue resources, graph IDs, timeline, speaker
roles and flag conditions. The route resolves localized labels against
the Russian base archive. Confirm current assignments in the actual
world. A resource or global flag alone cannot establish a reachable
branch. See [dialog signatures](../../../crates/candlekeep/data/runtime.md#dialog-signatures).

### Arrival and interaction

For each Volo build use the same-named replay mode. Start with `volo-check`
on the Basic Level copy. Verify both [original positions](fixtures/volo.json),
the campaign, 17 counts, stage, templates and two clear research flags.
Confirm the hero is controlled, both actors mobile, out of combat and
unreserved, and the nearby candidate valid. Volo starts in `WLD_Main_A`.
Repeat the observation after quickload.

`volo-arrival` permits selector 1 after a positive preflight. Confirm
`TeleportTo` and then both actors' positions, templates and loaded
region. Require both measured separation and game distance within the
placement radius. Check `arrival.restored` after quickload.

For `volo-interaction` replay each step before proceeding.

| Selector | Required observation |
| --- | --- |
| 1 | `Arrived` with the independent placement checks |
| 2 | `Scrolls` with group 1 and the original Revivify |
| 3 | `Before` with inventory, both speakers, flags, control and distance checked |
| 4 | `After` following one ordinary player interaction with the identified actor |

Verify the input target independently. Check default and Osiris assignments,
speaker reservations, current resources and roles separately. A declined
query has no accepted output. Match `DialogStartRequested` to both UUIDs,
then a start and both joins to one instance. Nested signals may return
first. The [event verifier](src/conversation.rs) accepts at most 32
signals. The fourth join argument is a speaker index. The fourth leave
argument is `InstanceEnded`. Match exits by actor. Require an end signal
and live release separately. Quickload and check `Restored`.

### Two scenes

`volo-dialog` asks the stock two-speaker query for fixed resources.
It bypasses campaign selection. Follow selectors 1–3 above, skip the
manual interaction and continue only after each condition is satisfied.

| Selector | When to send | Require |
| --- | --- | --- |
| 4 | `Before` with both actors and four scrolls | `OrdinaryRequested` and a true story result |
| 5 | Ordinary start and both joins | `OrdinaryActive` with both live speakers on the same instance |
| 6 | Natural end of ordinary dialogue | `OrdinaryEnded` with control restored and both speakers released |
| 7 | Following a verified release | `OperationRequested` and a true story result |
| 8 | Operation start and both joins | `OperationActive` with both live speakers on the new resource |
| 9 | Natural exit without surgery | `OperationEnded` with both speakers released and control restored |

Check the original and cinematic actors and four scrolls at
each camera cut. Check retirement and return of world models after the
scene. Never complete surgery. Quickload and verify both original actors,
inventory, flags and positions. `Restored` can follow a failed request.
`interaction.complete` requires both active scenes, both releases and
the subsequent verified reload.

### Rehearse the guarded branch

Only `volo-rehearsal` accepts selector 10, once between 6 and 7. It
changes two global flags and can trigger other story effects. Require
`Prepared` with `[0,0,0] → [1,0,0] → [1,1,0]` for Researching, Researched
and the hero's `GLO_Volo_StartON`. Check each flag name and value before
and after each request and the unchanged digest of participants,
inventory and dialogue checks. On a partial result reload the original
copy. Never invert the flags or retry.

Use `volo-route` to match each available answer to the graph. Stop at
node prefix `18a5b916` (phase 46) and quickload before another answer.
Continuing can reach `4a2835dc` and set StartON. After interrupting an
active scene require `operation_active` and `flags_restored`, with
`operation_released` and `complete` false. Do not send selector 9
for an interruption.

### Check the dialogue controls

The `answers` audit reads keyboard and controller pages and the shared
template from stock `Game.pak`. Compare an inactive sample, two answer
sets on one instance and a closed control. Verify the UI lock, owning
player, speakers, instance, `ShowAnswers`, `ContinueAnswer`, source
collection, row `Enabled` and actual visibility. A highlighted row,
color or list index cannot identify an available choice. Compare with
[Host UI](../../../crates/host/UI.md#check-a-dialogue-answer) and the
[Tadpole dialogue observer](../../../crates/tadpole/examples/paired_gear.md#inspect-a-dialogue-answer-collection).

### Match a recorded answer to its graph

~~~text
story-catalog answer DATA REPORT SAMPLE EXPORT NODE
~~~

Use the exact active `volo-dialog` or `volo-rehearsal` report bytes,
the corresponding `paired_gear --dialogue` sample and the complete
launch export. Derive the full node UUID from `volo-route`. Compare
`b960876e-bf66-92fb-f55c-41c39152798b` and
`bb90f8f8-d9df-4985-4c1b-3bd3c5604612` with their actual answer sets.

Verify the journal prefix, world, hero, roles, resource and instance.
The verifier compares exact Russian UTF-8 `BodyText` lengths and
digests, preserving markup. Only `observed` identifies a unique enabled
entry with `ShowAnswers`. A shared continue object takes precedence over
`hidden`. Inspect `missing`, `disabled` and `ambiguous` separately.
No result authorizes input or proves its effect.

### Wilderness camp control

~~~text
story-catalog camp DATA SAVE SHA256
story-catalog camp-check LOG IMAGE TOKEN PROFILE PIN PID BORN DATA SAVE SHA256
~~~

Compare the independently hashed LSV with the stock GustavX module
UUIDs, MD5s and Version64 values. Check mod markers separately. Compare
active `StorySave.bin` facts for `story.members`, assignments and flags.
Party membership, grove assignment and camp registration are independent.
After rescue, confirm Volo's actual camp assignment and dialogue.
Researching also needs a qualifying long rest for Researched.

Build `camp-check` for the read-only runtime comparison with one local
Astarion in `WLD_Main_A`. Check the campaign, positions, roles, inventory,
registrations and flag values before and after quickload. Eligibility
alone cannot establish which dialogue a player will reach.

### Run offline fixtures

~~~text
cargo test --locked --offline --manifest-path sdk/examples/story-probe/catalog/Cargo.toml -- --ignored FILTER
~~~

Use a test name for `FILTER`. Set `GATEKIT_BG3_DATA` to the stock Data
folder for [answer controls](catalog/src/scene/answers.rs),
[scene roles](catalog/src/scene/controls.rs) and
[localized guards](catalog/src/scene/route/labels.rs). The grove check
also requires `GATEKIT_CAMP_A` and `GATEKIT_CAMP_A_SHA256`.
`same_camp_state` compares that copy to `GATEKIT_CAMP_B` and
`GATEKIT_CAMP_B_SHA256`. For [captured_boundary](catalog/src/scene/route/observed.rs)
set `GATEKIT_DIALOGUE_REPLAY`, `GATEKIT_DIALOGUE_SAMPLE` and
`GATEKIT_DIALOGUE_JOURNAL` to the paths of the report, sample and export.
