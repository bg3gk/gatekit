# BG3 observation tools

Compare private captures, decoded saves and recorded reviews. Each report
identifies the checked inputs. They do not register findings, authorize
input or apply changes to the game. For menu comparisons see [UI](UI.md).

Private reviews use [Candlekeep](../candlekeep/README.md#read-observations-and-reviews)
at `GateKit/research.sqlite` in the selected game view. The commands open
an existing catalog read-only. They never provision one or fall back to
another profile. A fresh frame or module comparison can run without
previous reviews. Replaying a reviewed action needs the recorded artifacts,
their matching trace and receipt, and an uninterrupted verified read of
each input on that image. A shared digest reference cannot supply a
private body. Each comparison reads one revision and rejects a catalog
change while resolving its inputs.

## Save and session checks

Build with `cargo build --locked --offline -p gatekit-live-provider --bins`.
Use a quiescent private profile and the [pinned LSLib binaries](src/decoder.rs).
A Manager workspace resolves to its own installed game view. The save
reader takes shared leases on the existing workspace and view. Session
comparisons require complete start, game and exit records that retain the
process creation time, workspace identity and installation digest.
Incomplete records cannot establish a matching process generation.

- `save-modules PROFILE dx11|vulkan PRIVATE_SAVE.lsv TOOLS [--session SESSION_ID]`
  locks the archive and extracts the module table from
  `meta.lsf/MetaData/MetaData/ModuleSettings/Mods/ModuleShortDesc`.
  Compare UUID, exact signed 64-bit version, folder and display name.
  A module list identifies save-time declarations. The caller supplies the
  renderer, checked against the image pin. A module declaration alone cannot
  identify the process, even if a receipt describes it as the origin.
- `--session` compares the entire SaveTime second with completed start, game
  and exit records. Require the same process, executable and renderer, and
  reject even a partial overlap with another recorded session in this profile.
  An external copy or unrecorded writer cannot be excluded by timing.
- `save-status Globals.lsx TEMPLATE STATUS` reads saved instances.
  `player-status Globals.lsx STATUS` requires one initialized custom player
  with an owner. `compare TEMPLATE STATUS BEFORE AFTER RELEASE` checks three
  ordered directories with `meta.lsx` and `Globals.lsx`. Require matching
  version, GameSessionID, GameID, level and creator entity. Pair STATUS and
  StatusMeta by ID, reject missing or ambiguous handles and compare sources.
  A changed handle demonstrates a different saved instance. It cannot prove
  which operation removed the original.
- `save-status plan-marker PROFILE SESSION` shows the two Rust proposals,
  conflict, preference and release. `review-marker PROFILE SESSION TOOLS BEFORE AFTER LATER`
  checks the marker and an independent control. Each checkpoint also needs
  `save.lsv`. Compare both LSX files and any retained LSF with fresh extracts.
  The module receipt must be current for the exact archive and image.
- `save-status review-policy PROFILE SESSION TOOLS PAK BASE EQUAL OPPOSED SCOUT [QUIET] [CLEAR] WRITER RELEASE`
  checks policy instances. Match the package against the
  [policy reader](src/bin/status/policy.rs). Supply CLEAR for the package
  that separates marker removal from replacement. The Scout
  instance must be started, self-sourced and last 12 seconds. After a distinct
  clear, the independent writer creates a different self-sourced 60-second
  marker. Release must preserve that handle, spell and lifetime without
  increasing remaining time. The active policy handle stays fixed through
  replacement. Release removes every policy. Only an exact match with an
  independently reviewed eight-archive observation can identify a recorded
  player action. Fewer checkpoints can establish saved state only.
- `save-status review-campaign PROFILE SESSION TOOLS PAK TOOLTIP CAST CLEAR WRITER RELEASE BASE_DIR SCOUT_DIR CLEAR_DIR WRITER_DIR RELEASE_DIR`
  compares five reviewed frame keys and five fresh archive reads. Require
  the two contributors in the tooltip and the ordered named combat log
  actions on Tav, one renderer session and PID, each frame within the
  corresponding save interval, matching package and unchanged ownership.
  Preserve the reviewer and source captures with the action record.

## Anubis state in a Basic_Level_A save

Extract `LevelCache/Basic_Level_A.lsf` from each selected archive and convert
the binary to LSX with LSLib 1.20.4. Retain both hashes. Run
`review-anubis-canary BASELINE_LEVEL.lsx POSITIVE_LEVEL.lsx` on that pair.
Use `--event` before the inputs for a saved sender and receiver. The reader
checks the serialized state. Verify the carrier PAK separately because the
module UUID and folder alone cannot distinguish its contents.
The [reader](src/bin/review-anubis-canary.rs) requires ModuleSettings
and Characters in both inputs. The baseline must omit the carrier UUID,
placement ID, configuration, state and Emit node. Each LSX is limited to
1 MiB. The archive itself can be larger.

1. In `ModuleSettings/ModuleSettings/Mods/ModuleShortDesc`, match one UUID
   (guid) and Folder (LSString) for the positive carrier.
2. Under `Characters/CharacterFactory/Creators/Creator`, match one TemplateID
   (FixedString) to the MapKey. Require a unique Entity (guid) and match it to
   `AnubisFramework/Component.Handle` (guid) and the unique ConfigName
   (LSString). A template alone cannot identify the running entity.
3. Component.TreeIndex (int32) indexes Tree children. Reject a shared or
   out-of-range index. SelectedNode (LSString) must be
   `DefaultCharacter.nodes.Idle.GateKitAnubisCanary.nodes.Emit`.
   Its unique State.Path is `DefaultCharacter.nodes.Idle.GateKitAnubisCanary`
   with Initialized (bool) equal to True.
4. State.ValueIndices Begin and Count (int32) bound a range of framework
   Variable children. Reject overflow, ambiguity and any out-of-range index.
   Select the unique Name (LSString) `played` within this range. Variable.Value
   has Kind (int16) 0 and Index (uint32) selecting Scalar. The Scalar's
   DataIndex node carries DataIndex and EntryIndex (int32). Resolve the Data
   with TypeName (LSString) `Boolean` and its Entry with Value (int8) 1.

The reader expects the `GateKitEffect` carrier, `GateKitAnubisCanary`
configuration and matching placement. For `--event` it requires both
`eventSent` and `eventReceived` in the same state instead of `played`.
See the [save layout and interpretation](../candlekeep/data/runtime.md#serialized-behaviour-on-steam-25605617)
for the limits of these checks.
