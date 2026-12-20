# Observe paired actors on a client

`paired_gear` reads an isolated Steam 27290467 client. Run
the [paired Dagger experiment](../../../sdk/examples/story-probe/README.md#two-actors-with-the-same-dagger-template)
first. Use one of the complete JSON reports from `story-catalog` and
the absolute path of the named profile. Never substitute a previous
session's report. A live renderer and its original private view are
required for these reads.

~~~powershell
cargo test --offline --locked -p gatekit-tadpole --example paired_gear
cargo build --offline --locked -p gatekit-tadpole --example paired_gear
& "$env:CARGO_TARGET_DIR/debug/examples/paired_gear.exe" $profile $equippedReport
~~~

1. With only Story Probe selected, use a `daggers-equipped` report
   before and after switching to melee, drawing and sheathing. Save the
   complete output for each state. Match observations to frames and
   the active camera separately.
2. After quickloading the original archive, obtain the `daggers` report
   from the same process. Pass its path instead of `$equippedReport`.
   Require the hero and original Dagger UUIDs in the current client and
   neither temporary UUID in its occupied UUID rows.
3. Repeat the experiment separately with the mod enabled. Resolve both
   actor and item UUIDs anew for every session.

## Inspect a dialogue answer collection

The [bounded client reader](../../session/src/client/dialogue.rs) also
supports the Host's [one-shot developer observation](../../host/UI.md#retail-view-model).
That surface needs no story package. The experiment below adds the
independent story identity and journal checks for a specific dialogue.

Use the [Story Probe dialogue experiment](../../../sdk/examples/story-probe/README.md#check-the-dialogue-controls)
on an isolated copy. Save a complete `volo-dialog` or `volo-rehearsal`
report from the current launch. Supply the absolute named profile
and that report. The command never selects a reply.

~~~powershell
& "$env:CARGO_TARGET_DIR/debug/examples/paired_gear.exe" --dialogue $profile $report
~~~

- Use `Before` after selector 3, `OrdinaryEnded` after 6, `Prepared`
  after 10 or `OperationEnded` after 9 as quiet controls. They require
  an empty dialogue registry. A rejected control is inconclusive.
- Use `OrdinaryActive` after 5 or `OperationActive` after 8. Keep the same
  report only while the instance, mapping and participants remain current.
  Acquire a fresh observation after changing the answer set. Never repeat
  a story command to collect a second view of the same instance.
- The observer recovers the launch from the private two-file package
  journal. It checks the selector sequence, Host world, campaign, actor
  pair, dialogue signals, story generation and current speaker queries.
  Further interaction steps, a quickload or a changed journal during
  collection invalidate the window. Only the first mapping is supported.
- In the client, compare the current UUID rows and a unique dialogue map
  key with the instance number in both the ECS component and view model.
  The only local player's `SelectedCharacter` must match the hero entry
  in the character registry and its entity handle. Its
  `PlayerCharacterProperties.ActiveDialogue` must match the independent
  dialogue registry, including absence for quiet controls.
  Both reads must agree. This is a bounded sample without the UI lock.
  It can miss intermediate changes and cannot prove thread ownership.
- In `client.dialogue.model`, compare `ShowAnswers`, the `Answers`
  collection, `AnswerIdx`, `Enabled`, highlights and `BoundEvent` with a
  contemporaneous frame. `ContinueAnswer.binding` can be `absent`,
  `separate` or `shared`. The last case records the collection index
  and marks the matching object with `is_continue`. Treat that reply as
  ambiguous even if the list still has enabled, numbered entries.
- `body` records the byte length and SHA-256 of the UTF-8 BodyText
  property without its terminator. Only an exact localization handle
  appears as `body.handle`. For localized text, use the
  [recorded graph check](../../../sdk/examples/story-probe/README.md#match-a-recorded-answer-to-its-graph).
  A highlighted row need not be enabled. No field here demonstrates
  active input ownership, effective visibility or a successful command.

For offline verification set `GATEKIT_BG3_BIN` to a stock bin folder.
The ignored `stock_dialogue_names` test resolves property registrations,
getter instructions and constructor table pairs in both checked images.
Set `GATEKIT_DIALOGUE_REPLAY` and `GATEKIT_DIALOGUE_JOURNAL` to absolute
paths of an eligible report and a complete JSONL export. The ignored
`replay_boundary` test checks the prefix ending at the corresponding
observation and rejects later interaction or reload, changed participants
and a different process lifetime. These tests open no running process.

~~~powershell
cargo test --offline --locked -p gatekit-session --lib client::dialogue
cargo test --offline --locked -p gatekit-tadpole --example paired_gear stock_dialogue_names -- --ignored
cargo test --offline --locked -p gatekit-tadpole --example paired_gear replay_boundary -- --ignored
~~~

## Inspect local players and input assignments

Use `$tool` for the `paired_gear` executable built above. Use an isolated, developer-enabled retail Host and its existing
`gatekit-dev` connection with a loaded local world. No story package or
other mod is required. This experiment samples a local session with a
server. It cannot establish a guest role or grant input ownership.

1. After the gameplay state of interest is observed, send these two
   commands. Save only the complete second reply to `$before`. Preserve
   the integer process creation time. Do not round-trip it through a
   floating-point JSON parser.

   ~~~jsonl
   {"op":"eval","source":"return dev.mark('players')"}
   {"op":"results"}
   ~~~

2. Read from the target named by this receipt. Use the absolute named
   profile directory. Save the entire UTF-8 JSON output to `$sample`.

   ~~~powershell
   & $tool --players $profile $before > $sample
   ~~~

3. Immediately repeat both commands on the same developer connection
   and save the second reply to `$after`. Check the interval offline.

   ~~~powershell
   & $tool --players-check $before $sample $after
   ~~~

The reader checks the profile, session, executable, digest and process
creation time and uses two bounded client copies. The separate check
links the exact opening file to the result and requires enclosing
performance counter marks, the same positive Host world generation,
continuous retained sequence numbers and no increase in reported drops.
If the first mark aged out, the generation changed, or either read
failed, the window is inconclusive. This cannot exclude intermediate
changes between copies or prove which pixels were presented.

Compare these witnesses separately.

- `client.roster.players` is keyed by opaque ECS registration handles.
  The local-player model inherits `IsLocalPlayer`, `IsHost`, `PeerId`,
  `PlayerId` and `UserId` from the base player. The selected character
  has an independent registration and a properties object with
  `OwnerUserID`, `IsListening` and `ActiveDialogue`. A non-null active
  dialogue must belong to the current dialogue registry and carry the
  same instance number as its client component. Compare
  `same_user_code` and `same_character_object` separately. A matching
  numeric code can include an unassigned default. Pointer equality with
  `DialogueCharacter` does not establish action permission. Treat
  `Layout` and `IsControllerCursorActive` as ordinary properties.
- `client.input` records a global switch and four engine slots. The
  paired mode branches write 1 and 0. The slot assignment path indexes
  a vector of 16-bit device codes per slot, a separate 32-bit mode code
  and a 16-bit device code. The branches distinguish codes 0 and 1 from
  3 through 10. The device code and vector can disagree. Keep each raw
  value, including negative or unassigned modes. Do not join a slot to
  a player by array order, the slot number or a coincident identifier.
- `client.input.ui.selector` is a separate value on the UI reached
  through the verified resource manager slot. The code path for 1 uses
  a 16-bit lookup key to select a signed input slot, then searches that
  slot's members for a controller code. The diagnostic copies these
  bindings only on that branch. `primary_key` records a separate lookup
  used when the caller supplies a zero key. Compare actual keys and
  player codes across a change in the player roster. A matching number
  alone cannot prove a viewport mapping. A value of -1 is not a slot.
- Compare the server user count and client link count with the roster.
  Capture keyboard and mouse, one gamepad, a second connected but
  unaccepted gamepad, two accepted users, independent character
  selections, a conversation with a listener and a return to one user.
  Change one input source at a time. Record the source as physical,
  virtual or unknown, the independent displayed layout and screen
  regions, and which player visibly responded. Repeat after reloading
  and on the other renderer. Neither a mode switch nor a device
  assignment can distinguish virtual from physical input.

For reproducible static checks, set `GATEKIT_BG3_BIN` and run the registration test for both
verified images. It prints the named getter references, inherited
constructor chain, device-selection branches and addressing operands.
The ordinary fixtures additionally cover a pending second device,
reordered assignments, a listening character, reused pointers, an
incomplete event sequence and a changed world in the same process.

~~~powershell
cargo test --locked --offline -p gatekit-tadpole --example paired_gear stock_input_and_players -- --ignored --nocapture
~~~

## Compare recorded observations

The offline command accepts 2–64 observations in acquisition order.
Supply the original full `daggers-equipped` JSON file first. If the
last observation follows a quickload, include the original `daggers`
report with `--restored`. Keep the raw bytes of both reports. Their
SHA-256 digests must match the references recorded by the observer.
The comparison never opens a profile or process.

~~~powershell
$observations = 'melee','draw','ranged','again','stowed','restored' |
    ForEach-Object { Join-Path $folder "$_.json" }
& "$env:CARGO_TARGET_DIR/debug/examples/paired_gear.exe" --compare $equippedReport @observations --restored $restoredReport
~~~

Check the two `subjects` at every step in the order hero, temporary
actor. The top-level `actors` and `daggers` give their UUIDs in that
order. Within each slot, `previous` on a part points to the last step
with the same part handle or visual address. The two reference steps
can differ. A change of `source` and `target` alone can be an ordinary
draw. A `visual_reassigned` link records a different part handle at a
previously observed visual address. Check the rig and skeleton slot
even when the resource and bone storage match. An intervening
`no_parts` sample leaves a gap in the evidence. Reuse of an address
does not identify the exact moment of destruction or creation.

The comparison rejects duplicate input files, a changed process,
component registration or world within a mapping, and a restored
observation without the corresponding report. It resets the part and
address history at quickload. Verify the file order against the
acquisition record separately. The input hashes identify files, not
their chronological order or authenticity.

## Evidence and limits

The tool checks the session token, PID, process creation FILETIME,
workspace, private executable path, supported image and SDL before
sampling. It uses only a query and read handle and calls no engine methods.
Treat registration RVAs from the retail component tables as candidates.
On each verified image, compare named component slots against the retail
tables using read-only inspection. The client anchor follows the
[system observations](../../candlekeep/data/runtime.md#reproduce-the-system-observations).
Component IDs, directory entries, field indices and strides are read
anew from the live world.

The two observations must agree on the client state, ECS handles and
generation salts, occupied rows, slot publication, model and skeleton
identities and attachment records. Each UUID is first matched in its
column and then independently resolved by handle. Labels come from the
renderer’s FixedString table. A missing label leaves the numeric ID
available. No socket is interpreted as a direct bone index.

Slot keys 3 through 6 are the candidate melee main, melee offhand,
ranged main and ranged offhand entries. The raw weapon set, unsheath
byte, visibility and equipment tables are independent observations.
`attached` requires a matching Dagger instance with an actual child
visual and reciprocal parent link. `requested` has an outstanding
request without a published part. `no_parts`, `visibility_only`,
`different_visibility_owner` and `not_observed` cannot establish a
visible model. A torn identity or incomplete page stops the reading.
No missing observation is treated as proof of a hidden or deleted item.

Absolute addresses apply to the recorded process lifetime only. A
changed tuple of visual, scene, resource, rig, bone storage and count
can expose a replacement. Equal addresses cannot exclude allocation
reuse. The two sets of raw visual transforms may differ as animation
advances. They are correlated by visual address after the identity
checks and do not constitute a single atomic pose or proof of a draw.
