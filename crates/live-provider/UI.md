# Reviewing BG3 UI observations

Compare declarations and extracted resources against independently reviewed
frames. The observation database opens read-only. They
cannot grant input authority or publish findings. A report identifies the
selected inputs and distinguishes them from a recorded claim on the same
subject, renderer, executable SHA-256 and package SHA-256. A withdrawal applies
only to its binding and operation. Preserve immutable receipt and trace keys
through renames and withdrawals.

## Replay an observation

Build `gatekit-live-provider` and `review-frame` in the same package.
`review-frame PROFILE SESSION_ID PRIVATE_BMP_FILENAME OBSERVATION`
compares a private 32-bit DIB with an operator's single-line observation.
It prints the capture key and reports any matching recorded review.
`gatekit-live-provider PROFILE REVIEWED_FRAME_KEY menu|world` runs agreement,
conflict, preference and release on that immutable frame. The label comes
from the operator. The replay rejects each attempted write. Neither tool
grants authority or records new findings.

For a named Manager profile, use the workspace root. Capture checks use
its own installed game view. The completed start, game and exit records
must identify the same workspace, installation, launcher and process
creation FILETIME. The frame timestamp must fall inside that renderer
generation. An incomplete record cannot establish that a reused PID
belongs to the observation.

## Reproduce a comparison

Build the tools together with
`cargo build --locked --offline -p gatekit-live-provider --bin ui-asset --bin ui-frame --bin review-ui-action --bin review-input-option`.
Use a private project profile, the pinned LSLib distribution, and an empty
working directory for extractions. Supply the frame keys in observation order.
The original BMP must match the private screenshot path, PID, timestamp,
attempt and SHA-256 in its reviewed record. A missing or withdrawn read,
ambiguous control or inconsistent image cannot establish an outcome.

- `ui-asset MENU.xaml --inspect root` prints the root. Use `load-game` for the
  unique LoadGameOpen binding or `parameter-bindings` for ordered source
  declarations. Static controls have no runtime action authority.
- `ui-asset MENU.xaml --request REQUEST.json --emit-style-action OUTPUT.xaml`
  resolves [the load-list declaration](ui-main-menu/open-saves.json).
  Use `--emit-loaded-press` with [the panel declaration](ui-main-menu/research-panel/open-details.json)
  on the composed menu. Retain the compiler's standard output as the report.
- `ui-frame review FRAME.bmp GateKitResearchResult details` reads an ordered
  marker across adjacent scan lines. A matching marker supports visibility
  in that image. Absence alone cannot establish hidden state. Use
  `ui-frame review FRAME.bmp KEY... mode` for one to eight distinct input
  indicators. More than one visible candidate is ambiguous.
- `review-ui-action PROFILE BEFORE AFTER PAK REQUEST.json REPORT STAGING LSLIB WORK [PANEL.xaml]`
  re-extracts the stock menu and packaged markup, checks target and expected
  state, and compares the compiler report and complete resource bytes.
  For `prospective-declaration` the package, request and report must predate
  game startup. Timestamps alone cannot authenticate staging.
  `retrospective-equivalence` establishes byte equivalence only.
  The panel requires prospective staging and the [source panel](ui-main-menu/research-panel/Panel.xaml).
- For `prospective-module-enable`, replace the panel argument with
  `UNCHECKED CHECKED UNCHANGED HUD MODULE_RECEIPT SESSION_RECEIPT [HOT_EMPTY]`.
  `BEFORE` and `AFTER` identify Pause and Load Game. The optional empty
  Installed frame must precede the other trial in a separate process.
  Require a matching save module list and a distinct save-to-session
  correlation for the exact renderer, build, PID and session.
- `review-ui-action override-cycle PROFILE PAK LSLIB WORK STAGE_NS BASELINE HOT REOPENED REFRESHED COLD INSTALLED`
  compares six observations across two processes. The first four belong
  to one session. The last two belong to the restarted session. Check
  publication time between baseline and hot observations, unchanged
  Installed pixels after reopen and Refresh, and result-marker counts
  of zero and one in the hot and cold menu respectively.

Each review needs an independent account of inputs, the visual result and
the relevant staging conditions. Preserve the reviewer and procedure with
the evidence. Time limits and timers in diagnostic resources cannot prove
completion. The comparisons do not establish a live call, delivery by a
particular device, or satisfaction of a frame deadline.

## Gameplay input options

Use `review-input-option PROFILE FIRST SECOND THIRD PAK TRIAL LSLIB WORK [LAST]`.
For a selection, pass the value on reopening (`Automatic`, `Keyboard` or `Controller`). For
`bounded-return` use the automatic, owned and restored observations.
For `bounded-superseded` supply all four observations including the late one.
Use `review-input-option controller-route PROFILE ROW FOLLOWUP PAK title|world LSLIB WORK`
for gamepad startup. Check the private desktop, launch layout, absence of
desktop input at launch, PID, image, session and both Core and Clairmont
resources. The visible state of a widget does not establish ownership of
the layout, reception of an event, or persistence on another surface.

Track the view model of the selected widget and the exact field.
Arm release only after confirming the matching change. Invalidate
the pending release on another change or unload. An independent
selection of the same value without an event is unobservable.

## Sampling and field evidence

For an isolated, verified renderer session, the [thread sampler](../game/src/bin/gatekit-thread-sample.rs)
records individual process snapshots. Check the session, PID, process creation
FILETIME, renderer and SHA-256 before comparing relative addresses. Keep the
thread, Unix timestamp in nanoseconds, module and order of all frames. A
question mark denotes an unresolved frame. A sample with no primary-image
program counter is a miss. A missing series manifest leaves the series
incomplete. Never infer zero loss from a series of independent samples.

For a reversible field, bind the selected owner, lifetime generation, relative
offset and width to the same session, executable, module and action. Observe
the baseline before apply, changed bytes after apply, ownership and the same
changed bytes before release, then the original bytes after release. Require
the recorded process lifetime to contain every observation in this order.
Check the digests of the linked session and action. A stable pointer
and submission time cannot establish that the owner is still alive.

## Build 25605617 observations

For the menu and startup navigation subjects, use
`candlekeep --db CATALOG findings SUBJECT` and match the renderer
and image. `bg3.ui.gamepad-start.declarative.open-controller-options`
covers navigation to controller options. Confirm the launch layout
before any test input, then read the selected value after changing
devices. A visible row cannot prove that the device mode is locked.

### Stock menu and module discovery

Use `bg3.ui.main-menu.declarative.open-save-list` for LoadGameButton
and OpenLoadGameDialog, and `bg3.ui.main-menu.mod-research-panel.open-details`
for the panel toggle and details marker. A reference without the original
frame and declaration cannot qualify an action. Compare the Installed
row at startup with the same list after adding a package, reopening
Installed and refreshing Browse. Verify the selected module in the save
independently of the checkbox.

## Engine observations on Steam 25605617

Use [Candlekeep's UI notes](../candlekeep/data/runtime.md#ui-and-input-on-steam-25605617)
with the full SHA-256 from `candlekeep --db CATALOG images`. Compare each
site with its binding, exclusions and instruction phase using
[Tadpole](../tadpole/README.md). A post-store stop, a return address
and a function entry have different meanings. Recheck the current root,
process creation time and object lifetime for every live observation.

### UI update and presentation

Use `show ck:244` through `show ck:248` to distinguish the update
candidate, root store, post-store stops and Vulkan return address.
For source labels in those bindings, U covers root lifetime, B raw
bytes, G execution and data watches, P object fields and V presentation.
Compare the 278-byte update range to the raw digest for that image.
Check publication and clearing separately. Discard every reference to
the previous root when the owner slot clears.

### Device consumers and layout

Read `ck:249–253` for input dispatch and `ck:254–259` for Toolkit types.
P identifies observed device branches and object stores. S identifies
static SDL dispatch. Compare the event instance and button across down
and up, then check the effective layout in the same object's generation.
An input method write and a visible prompt require separate observations.
Neither establishes a supported layout selection or locking operation.
