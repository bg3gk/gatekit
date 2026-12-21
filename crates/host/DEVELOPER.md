# GateKit developer sessions

## Offline replay

Install GateKit Tools through Manager or extract the ZIP. Run these commands in its directory.

~~~text
gatekit-dev --offline examples/inspect.jsonl
~~~

The example selects a sheathed bow, subscribes to the first draw event and
compares the two snapshots. The last result contains one change to `drawn`
from false to true. Each reply carries `offline: true`. The timestamps
describe the replay. No session, profile, catalog, SDK or debugger is needed.

Use one UTF-8 JSON object per line. The file limit is 1 MiB and 4,096 lines,
with 16 KiB per command. A `sample` supplies the object kind, ID, generation
and properties. A new generation invalidates the previous instance. Use
`identity`, `call`, `rust` and `results` as in a live session. Live actions,
reloads and UI access are unavailable. The first invalid command ends
the replay with a line number.

## Connect to the game

Start a private profile with GateKit enabled. Use a test copy of the save.
The developer switch applies only to this launch. A vanilla launch has no
Host and rejects the switch.

~~~text
gatekit run -p Lab --develop --inactive --mute
gatekit-dev Lab
~~~

Run the second command in another terminal after the first SDL event poll.
For a display name or profile ID, set `GATEKIT_HOME` in the second terminal
to the absolute folder containing Manager. When unset, the tool looks
beside its own executable. An absolute profile path bypasses the catalog.
Use an ID or full path for duplicate names. The first reply
identifies the process, creation time, profile, session, renderer, build,
image hash and paths for scripts, code and catalog staging. A connection pins one instance.
Closing the tool keeps gameplay independent of the research session.

For an interactive launch omit `--inactive` and make the game visible.
Press **Ctrl+Shift+F12** in the foreground game window. Try
`objects ["item"]`. The console accepts committed
UTF-8 text when SDL text entry is already active. Otherwise the keyboard
fallback covers printable US ASCII. GateKit leaves the game's text mode
unchanged. Hidden and inactive launches disable physical input to the panel.
The external console supports UTF-8 and multiline source encoded in a
single JSON line. The external tool is optional.

| Keys | Panel action |
| --- | --- |
| Ctrl+Tab | Switch between command and script drafts |
| Enter, Shift+Enter | Execute a command or insert a newline. Enter inserts a newline in scripts. |
| Ctrl+Enter, Ctrl+Shift+Enter | Run the draft or run the saved revision |
| Ctrl+P | Preview Rust against copied observations |
| Ctrl+Shift+P, Ctrl+Shift+R | Preview or run only the selected Rust fragment in either draft |
| Ctrl+N, Ctrl+O | Create a draft or browse profile scripts |
| Ctrl+S, Ctrl+Shift+S | Save or choose a new file name |
| Ctrl+I, Ctrl+F | Inspect a result or find text |
| Tab | Complete the current word or list matches. Click a suggestion to replace the word without running it. |
| Ctrl+Up, Ctrl+Down | Browse command history |
| Ctrl+Z, Ctrl+Y | Undo or redo |
| Page Up, Page Down, Ctrl+L | Scroll the transcript or clear it |
| Escape | Leave the current interaction or close the panel |

The selected fragment must stand on its own in the current Rust session.
Surrounding lines are excluded. An empty selection submits nothing.
With text highlighted, the toolbar offers **Run selection** and **Preview
selection**. Ctrl+Enter and Ctrl+P still apply to the whole draft.
Changing the selection while its preview is in flight discards that preview.
Running a selection keeps the draft and saved revision intact.

The console occupies an opaque GPUI region inside the game frame. The
worker consumes the latest complete paint request. The graphics adapter
copies a completed region before presentation. The editor accepts 8,192
bytes per draft. Losing focus releases input while keeping the panel open.
One evaluation can run while you edit. Closing the panel leaves accepted
work and session variables intact. Replies belong to the submitting editor.

### Console state

Read the current model with `{"op":"call","name":"consoleState","args":[]}`.
Use its revision as the first argument of `setConsole`. For a closed console
at revision zero, send the following through `gatekit-dev`.

```json
{"op":"action","name":"setConsole","args":[0,true,"objects [\"item\"]"]}
```

Wait for the matching `consoleChanged` receipt and check `details.committed`.
Read the model again to inspect `open`, `focused`, frame bounds and
`editor.tabs.console.text`. The optional last argument replaces the command
draft without executing it. To close, supply the latest revision and
`false` alone. A stale revision rejects the change. Model state cannot
establish whether a particular game frame contains the rendered pixels.

To select a tab, replace its buffer or move the selection, pass an object
instead of a command string. For example, with an open editor at revision 7,
select the first three bytes of a Rust draft in reverse.

```json
{"op":"action","name":"setConsole","args":[7,true,{"tab":"script","text":"let n = 42;","selection":[3,0]}]}
```

Choose `script` or `console`. Omit `text` to keep the buffer. The optional
pair contains anchor and caret in the resulting text. A script edit requires
an open editor. Linked scripts are read-only. Edits neither execute code nor
write files. If the surface fails after a committed edit, the model reports
`open: false` at a new revision. Reopen without a draft to inspect the edit.

Bounds are left, top, width and height in game pixels. Both document
selections use byte offsets into UTF-8. Line and column start at zero
and count Unicode scalars within each line. A compact snapshot reserves
space for the complete command, script and dialog input. Check truncation
flags on logs, previews, explorer and history. A pending request or modal
dialog prevents draft replacement. The script tab retains its own undo
history.

Press **Ctrl+Shift+F10** to open the separate conflict inspector. The
two panels are mutually exclusive. Use the external console for
[semantic UI queries and actions](UI.md) while inspecting conflicts.

## Inspect equipment

The panel and `gatekit-dev` share built-in Rust operations. Enter the
command name followed by an optional JSON argument array in the panel.
Use `help` for available names. In Tools send one JSON object per line.
Keep stdin open for asynchronous work.

~~~jsonl
{"op":"identity"}
{"op":"call","name":"objects","args":["item"]}
{"op":"call","name":"selectUnique","args":["item"]}
{"op":"call","name":"selectedItem"}
~~~

If several items match, pass one listed `token` to `select`. An empty list means the inspector has no
observations for that kind. An equipment provider supplies observations
during the visibility phase. A row identifies the displayed character,
item, view, slot and any available model and skeleton. Its camera describes
the sample. All of these identifiers are opaque and local to the session.
One row cannot establish ownership of a cinematic copy or a final render.
Reports describe the last supplied sample. A partial batch does not indicate
that omitted actors have disappeared.

Use `objects` to discover other kinds. Select a sheathed weapon and issue
these requests before drawing it. The one-shot watch retains its own
baseline until delivery, cancellation, instance replacement or world exit.

~~~jsonl
{"op":"call","name":"mark","args":["Bow sheathed"]}
{"op":"call","name":"once","args":["Drawn",["drawn","visible","visual"],"Bow drawn"]}
{"op":"call","name":"begin","args":[5000]}
{"op":"results"}
~~~

Only one semantic observation can run at a time. To end it before its
deadline, call `finish` with the ticket from `begin`. To cancel a watch,
pass the original token and event name to `cancel`. The `results` command reports recent events, changes, dropped work and completion
reasons. A comparison requires the same surviving snapshot references,
object instance and field set. Reselect after a generation or world change.
Marks inherit their callback target even if the user changes selection.
Field availability depends on the provider. Tick and frame appear only
when actually supplied. The source thread and timestamp precede worker
delivery. Sequence numbers order processing on the inspector thread.
Live results include the Player identity and each available
`qpc_100ns` reading at the observation source. This is the same
performance counter as `frames[].color.source_qpc_100ns` in a renderer
series. Several item observations can share the stamp of one batch.
An explicit `mark` is stamped where the command runs. Offline replay
has no live source counter.
Results report `world` for the local Host generation and
`equipmentWorld` for the independent equipment provider. Zero means no
current observation in that domain. Equipment can appear before the local
server qualifies. Compare identifiers only within their own domain.
A world departure expires selections and callbacks for its objects.

The inspector holds up to 128 objects, 32 snapshots, 16 one-shot watches, 128
event records and 64 queued work items. One record carries up to 4 KiB
of details. Recent results include at most 16 events and 24,000 bytes of event
data. A semantic window lasts 1–10,000 ms. Selection, snapshots and
Rust values live only for this developer session.

### Read an event page

Before an action, record `epoch`, `sequence` and `dropped` from
`{"op":"results"}` on the same connection. After the action, use that
epoch and sequence as shown here for epoch 7 and sequence 42.

~~~jsonl
{"op":"call","name":"results","args":[{"epoch":7,"after":42,"event":"fit"}]}
~~~

Pages scan the retained events of the current epoch in processing order.
The optional `event` matches one exact name before the row and byte limits
apply. Omit it to read all event types. Use `after: 0` to start at the
beginning of the epoch. A stale epoch fails the request.

The interval excludes `after` and includes `through`, which defaults to the
current sequence. While `more` is true, repeat the call with `after` set to
`next` and `through` fixed at the first reply's value. A page does not pin
records. A true `gap` means the interval overlaps evicted history, even
if the missing event types are unknown. An increase in `dropped` signals
lost work independently of eviction. Neither case establishes complete
coverage. Reading a page leaves Rust subscriptions unchanged.

### Identify a fit contributor

In `results`, select a `fit` event for the current world, operation,
provider generation and service revision. Match `request_sha256` against
the provider's SDK-encoded request, including its pass identity. Each
entry in `replies` identifies a native or Wasm handler by package and
generation. It includes the SHA-256 of the entire encoded response.
Entries follow delivery order. The inspector
keeps the first eight entries. A nonzero `omitted` count means attribution
is incomplete.

Host reports delivery after copying the batch to the provider. A service
revision change during dispatch suppresses the receipt. An absent event
cannot prove that a handler was idle. Check the provider's input and output,
publication and subsequent engine observation to establish an effect.

## Rust submissions in Tools

Use the pinned Rust toolchain with the `wasm32-unknown-unknown` target.
Tools resolves the guest libraries in `cells` beside `gatekit-dev.exe`.
The compiler runs outside the game. Submit only trusted local Rust.
A compiled guest reads copied observations and has no game imports.

~~~jsonl
{"op":"rust","source":"let mut draws = 0_u64;"}
{"op":"rust","source":":on Drawn { draws += 1; (draws, sequence) }"}
{"op":"rust","source":"draws"}
{"op":"rust","source":":off Drawn"}
~~~

In a live session, Host signals Tools when observations change. An active
handler receives matching events without another command. Delivery can
combine several events. The CLI emits a JSON record with `event` set to
`rust` for handler output or a gap. Offline replay delivers pending events
before the next Rust submission.
For active subscriptions the coordinator reads any missing portion of
the captured interval from the inspector's retained history. Newer events
belong to the next delivery. The expression's `obs` keeps its original
recent snapshot. Check `gap`, `lost`, `through` and `deliveries` before
interpreting a count. A gap means coverage is incomplete, even when some
events were recovered. A world change retires
handlers. A failed handler reports its error and retires. A rejected
submission leaves previously committed values intact. Check the inner
`error` or `value` as well as the transport reply. Use `obs` to inspect
the current results, `:vars` to read owned values and `:handlers` to list
subscriptions. For compiler setup and limits see the
[Rust cell compiler](../workbench/src/bin/gatekit-dev/cells/README.md).

With Tools connected, enter `rust let before = obs;` in the panel.
Use `rust before` or send `{"op":"rust","source":"before"}` from the same
Tools connection to retrieve the value. Disconnecting releases the
workbench. The panel rejects replies belonging to another editor or world.
Built-in commands remain available without Tools.

### Preview and scripts

Try `preview obs["events"].as_array().map(Vec::len)`. Preview is explicit.
It uses the same Rust compiler and copied observations as execution.
A preview never installs handlers or commits functions, variable changes
or evaluation history. Live subscriptions keep receiving events.
A multi-statement script runs as a Rust block with private locals and
returns its final expression. To keep a variable or function available
to later commands and handlers, submit its declaration on its own.
For example, paste this block into the script tab.

```rust
let events = obs["events"].as_array().unwrap();
let last = events.last().cloned();
(events.len(), last)
```

Tools lists UTF-8 Rust files below `Scripts` in the selected profile.
Use `scripts`, `open kit/events.rs` and `save kit/events.rs` in the panel.
A save checks the SHA-256 revision read by the editor. New files require
an unused name. Files above 8 KiB and up to 16 KiB open by reference.
Use Ctrl+P on a reference to preview the complete file. An editable
script previews the current draft, including unsaved changes. To select
a saved revision explicitly, use `preview-file kit/events.rs SHA256` or
`run-file kit/events.rs SHA256`. A changed file must be opened again.
A script only runs on explicit request.

The live JSON interface accepts `preview`, `scripts`, `open`, `save`,
`preview-file` and `run-file` as operations. Send command arguments in `source`.
For example, `{"op":"save","source":"kit/events.rs -\nobs"}` creates
a file. Supply its returned revision in place of `-` for an update.

## Capture from the game

In a live session, submit one request per successful command. Store the
ticket and request its status in a later evaluation.

```jsonl
{"op":"call","name":"capture","args":["shot"]}
{"op":"call","name":"captureStatus","args":["<returned ticket>"]}
{"op":"call","name":"capture","args":[{"kind":"gif","duration_ms":5000,"fps":10}]}
{"op":"call","name":"captureStatus","args":["<returned ticket>"]}
{"op":"call","name":"capture","args":[{"kind":"series","duration_ms":5000,"interval_ms":100,"size":"1280x720","gif":true}]}
{"op":"call","name":"captureStatus","args":["<returned ticket>"]}
```

The short names `shot`, `gif` and `series` use CLI defaults. A shot is a full-size PNG. A GIF requests five seconds at ten samples per second inside 1280 × 720. A series requests five seconds of full-size PNGs at 500 ms intervals.

In a request object, `size` sets a bounding box. For a particular renderer surface specify `"presented":true` and optionally a positive `generation`. A GIF takes `fps` from 1 to 100. A series takes `interval_ms` and optionally `"gif":true` to produce the replay from the same frames. Set `duration_ms` from 1 to 60,000 for a GIF or series. A series accepts `count` instead of duration. Limit the requested schedule to one minute and 1,000 samples. The observer chooses the session directory. Paths and isolated layers are unavailable here.

The ticket is prepared during evaluation and submitted only on success. A failed command releases its reservation. Event callbacks and offline replay cannot submit captures. Check for `queued`, `accepted`, `published` or `failed`. Publication can include a partial GIF. Inspect `result.complete`, `result.missed_intervals` and any error or warning. Capture status expires when its slot is reused. For another session use a new ticket.

### Capture a world transition

Keep one developer connection open while a Host world is active.
Arm one PNG before leaving that world. The deadline runs from successful
submission and defaults to 30,000 ms. Choose 1–30,000 ms.

~~~jsonl
{"op":"call","name":"capture","args":[{"kind":"shot","event":"world.leave","deadline_ms":30000}]}
{"op":"call","name":"captureStatus","args":["<returned ticket>"]}
~~~

Wait for `armed` before initiating the transition. Check the returned
world and surface generation. `accepted` only reserves output capacity.
Repeat the status command after leaving the world. `resolving` means
the observer still owes a result. Save the `published` receipt and PNG
together. When available, match the counter in `result.trigger.event_qpc_100ns`
to the Host world leave record in `{"op":"results"}`.
Match the `profile_id`, `player_session`, `image_sha256` and
`process_creation_filetime` fields of `result.trigger` to the developer
session. Compare the process birth as decimal text to keep every digit.

The signal comes from the Host when it observes the previous world
ending. It selects the first qualified renderer capture scan after the
signal. An input timestamp, the first visible pixels of the new world
and actual display time are separate observations. An occupied plane,
uncertain ordering, a missed first transfer, a different surface or a
new world before acquisition can prevent capture. Disconnecting retires
pending event requests. Event captures require a renderer and never
switch to window pixels. Other events, GIFs and series cannot use this
trigger.

For an independent check collect an overlapping `performance --frames`
report and save the published receipt and results. Use
[`gatekit-lab edge`](../game/CAPTURE.md#capture-the-first-eligible-scan)
to compare the Host counter and the adjacent presentation callbacks.
Supply `--png` with the saved image to check the exact encoded bytes
against `result.trigger.png_sha256` and decode the RGB pixels.

### Correlate a recording

To time an observation during a recording, wait for `accepted`, mark the
transition and save the JSON lines from `gatekit-dev`. Request results
promptly and again after the event. The recent window is bounded.

```jsonl
{"op":"call","name":"mark","args":["Inspect the shield"]}
{"op":"results"}
```

The source workspace includes `gatekit-lab correlate` for matching these
results to a timed PNG series. It reports counter order and gaps.
Verify the corresponding PNG before asserting that a change was visible.

## Run a package experiment

In a developer session, a native provider can subscribe to `RESEARCH` and
define its own positive 32-bit action numbers. Consult the provider's
protocol before sending one. Discovery has no side effects. In the
example below, replace the package ID and selector with the provider's
documented values.

~~~jsonl
{"op":"call","name":"run","args":["example/probe"]}
{"op":"results"}
~~~

Check the returned `session`, `package`, `revision` (package SHA-256),
package `generation` and Host `world` before calling `run` again with the complete returned object and the numeric selector as its two arguments. Discovery
requires a subscribed package in a running local world. The inspector
accepts one outstanding action across experiments and reloads.
Only an explicit console command can dispatch an action. The inspector parses all arguments before queuing a request.

Match the queue ticket to the `run` record. The event thread rechecks the
target and the live client and server before invoking the one subscriber.
A save, a changed world, a stale revision or a withdrawn subscription can
prevent delivery. `delivered = true` means the callback returned. Check
the provider's own observations for acceptance, completion and restoration.
If the reply was lost, inspect the session before issuing another command.
The Host never retries an action automatically.

### Compare two published views

Choose distinct items that appear in both views. Record the session,
epoch, world and equipment generation before reading either view.
Compare source IDs and order only for complete publications from the
same owner. Recheck the session and generations before marking the
result in the inspector. A snapshot describes the published frame and
cannot establish whether a preview is still open.

## Reload in the running profile

Use the connected tool's `staging.code` or `staging.catalog` path. Place an
unpacked, complete package below the corresponding directory, for example
`example/rule/manifest.toml`. Keep the installed package intact.
Publish a finished tree before issuing the command.

~~~jsonl
{"op":"action","name":"reload","args":["example/rule"]}
{"op":"action","name":"reloadCatalog","args":["example/rule"]}
~~~

Send one action at a time. The initial response carries a ticket.
Wait for `result.event` equal to `action` and match
`result.receipt.details.ticket`. The receipt survives eviction of older
events from `results` while connected. Disconnecting drops the notification
without undoing a publication. If the outcome is unknown, check the active
revision before taking further action. An ordinary `call` also works when
the caller reads the event history directly.

For reloads the receipt contains `committed` and either a revision or an
error under `details`. A two-argument `run` reports `delivered`, which only
confirms delivery to the selected handler. An accepted request is
distinct from a successful publication. Verification and catalog construction
run on the inspector thread. Host publishes at an SDL boundary.
A world entry, world exit or catalog change during preparation invalidates
the candidate. Check the current world and revision before staging again.
Calling `reload` without arguments prepares the staged active Wasm guests
and data patches together. For a data patch put one complete GKM in
`staging.code/<package-id>/`. Keep its manifest, variant, dependencies,
schema and file inventory unchanged. Only non-native record operations
can change. A stale player choice or a changed input to a generator
requires a fresh resolution before launch.

Subscribers must collectively read all changed record sets and each must
acknowledge the prepare event for that attempt. If a check fails before publication,
Host aborts the proposal and retains the active group. After publication,
a missing commit acknowledgement leaves the consumer result unknown.
Check the revision in the error before retrying. Verify the effect in the
world separately. Replacing a whole native plugin, physical assets,
native game records, schemas or contracts requires a restart.

### Replace a native responder

Declare exactly one replaceable handler in the installed package using
`client.respond(import, gatekit_sdk::replaceable_handler!(lamp, adjust))`.
Build a separate Rust cdylib using `gatekit_sdk::native_responder!(lamp, adjust)`.
The function must be synchronous and pure. It cannot own tasks, engine
registrations, GPU objects or persistent state. The installed plugin keeps
its subscriptions and owns all resources. Native code runs with the game's
privileges. A matching descriptor cannot establish safety.

Put the finished DLL at `staging.code/<package-id>/<lowercase-sha256>.dll`.
Call `reloadResponder` with the package ID and the 64 hexadecimal digits.
Use `installed` as the second argument to restore the original function.
Check the ticket's `reload` result for the image, target and committed
revision. A change advances both the package generation and service revision.
Reapplying the active image preserves both. Host checks
the digest, sole entry point, ABI, operation, phase and both complete wire
layouts before loading. Publication fails if a call is still executing or
the session changed. Inspect the outcome before issuing another command.

The process retains each distinct loaded responder DLL until exit. The
result reports `retained_images` and `mapped_image_bytes` when available.
The latter sums PE image sizes, excluding dependencies and private heap
allocations. Limits are 32 MiB per file, 32 loaded images and 128 MiB
of mapped images per process. Reusing a digest reuses the image. Restart
before loading another distinct image past either session limit.

For an offline check, run `cargo run --locked --offline --example verify`
in the [transform fixture](fixtures/transform). It builds a native provider
and Wasm guests, then tests batch handling, isolation and recovery.

In a running profile, subscribe with `:on fit obs` before switching
responders. Match the committed revision, contributor, generation and
response digest to a fit event. Try an incompatible candidate, reapply
the active digest and verify the revision stayed fixed. Restore
`installed` and verify the observed effect separately.

### Replace a translation catalog

`reloadCatalog` replaces the translations and their private Wasm formatters
together. Match the staging manifest to the installed package. A new module
restores retired formatters for that package. Other packages keep their
previously published edits and formatter instances. Host delivers
`CATALOG_CHANGED` on commit.
Failed or stale replacements leave the active catalog and revision intact.
This updates Host message queries. Rebuild the game localization archives
and restart to change already mounted native strings.

### Verify a visibility conflict

Use a test profile with a visibility provider and a rule that initially
agrees with it. Start with a visible stowed bow and no saved choice.
Record its identity and view in the [equipment inspector](../desktop/README.md#equipment-decisions).

Stage a variant that hides the bow. Reload the rule and check the
committed revision. Find the new `RangedMainHand` disagreement for the
same item. Preview the rule and verify the bow remains visible. Apply
the choice and wait for an observation with
reason `Player` and observed visibility false. Compare the frame, then
reset using the new receipt. Check for a fresh disagreement, observed
visibility true and a visible bow. An empty `applied` field gives no
evidence of a write in that generation.

Restore the original Wasm file in staging and reload it. Check the commit
and renewed agreement in the same world.

Repeat on DX11 and Vulkan. Keep the actor and item fixed through each
sequence. If the game replaces the displayed model, select the new
instance before comparing its state. Check that reset removed the saved
choice and left unrelated rules intact.

## Investigate one transition

The coordinator loads the Tools catalog from `data/catalog.jsonl` into
memory when present. To use your own findings, supply `--candlekeep`.
The coordinator opens that database read-only instead of loading the
bundled catalog. A malformed catalog fails the connection.

~~~text
gatekit-dev Lab --candlekeep PATH_TO_CATALOG.sqlite
~~~

Use `{"op":"changes","after":0}` to read up to 64 revisions. For an exact
location, pass a decimal RVA in `lookup`. The result includes symbol names,
aliases, revisions, notes and the evidence for that offset in the running
executable. An empty `symbols` array means the database has no match.
Without a database the result contains only the location. A match alone
establishes neither safe access nor permission to invoke a function.

In the panel enter `tools help`. Use `tools lookup 0x1e240` to check an
offset or `tools resolve NAME` to limit matches to the running image.
Pass up to 64 space-separated offsets to `tools lookup` for a single
database snapshot. Multiple offsets return an array in request order,
including duplicates and entries with no matching symbols. With a catalog
attached, each row includes the same `catalog_revision`. For another
registered image, copy a full digest from `tools images` and use
`tools lookup --image SHA256 RVA` or `tools resolve --image SHA256 NAME`.
`tools resolve --all NAME` returns bindings across images. These selections
apply only to the current catalog query. Live review stays bound to the
running executable.
`tools search TEXT` searches names and aliases across images and returns
up to 64 symbols. `tools show ck:1` displays a complete symbol record.
Use `tools images` to inspect image identities and `tools changes 0`
to read a revision batch. `tools tadpole` lists the protocol reference.
Append an operation name for its descriptor or `--full` for the entire
catalog. These queries only display help. The feature flags describe
the library linked into `gatekit-dev`. Run `tadpole api --full` to check
the standalone executable's build separately.

With an operation evidence catalog, use `tools subjects NAME` to find
stable subject IDs and `tools history SUBJECT` to inspect their history.
`tools receipt SUBJECT KEY` reads a recorded observation and its current
reviews. `tools review SUBJECT read` selects the current review for the
session renderer and primary executable. Use `location` or `action`
instead of `read` for the other independent reviews. A null review
means no decision was recorded for this exact combination.

The external client accepts the same queries in a JSON line.

~~~jsonl
{"op":"tools","source":"lookup 0x1e240"}
~~~

Results over 4096 UTF-8 bytes include a `next` command. Press Ctrl+J
or click Next in the panel. In the external console, remove the leading
`tools ` from that command and send the rest as `source`. Concatenate
the `text` slices without separators. Each connection retains one result
of up to 8 MiB. A newer tool result, world change or disconnect expires it.

### Inspect the executable on disk

Use the start RVA of a function in the selected renderer's unwind table.
Replace the example offset with one verified for that image. In the panel
enter `tools inspect 0x3ac8210 report xrefs`. The external equivalent is

~~~jsonl
{"op":"tools","source":"inspect 0x3ac8210 report xrefs"}
~~~

Tools pins the file selected at connection and checks its SHA-256. The
command accepts an RVA, a view and optional `xrefs` for the report.
It reads no process memory. The panel receives a text page directly.
The external client gets `started` followed by an `inspect` event with
the page in `value`, or an error. Each page holds up to 18 lines or
4096 UTF-8 bytes. Reading subsequent pages reuses the exact listing.

The default `report` combines Ghidra pseudocode, available Candlekeep
notes, memory operands and instructions. Add `xrefs` for static references.
Choose `code` for pseudocode and its notes alone. Check the image hash,
function RVA and catalog revision. Use `tools lookup RVA` for missing
annotations. Check reconstructed types and branches against instructions
and separate runtime evidence. File analysis cannot establish execution.

The `asm`, `fields` and `rust` views show instructions, explicit memory
operands and a Rust-style sketch of those accesses respectively. These
views skip Ghidra. The sketch omits values and control flow. Without a
packaged Tadpole worker, JDK or Ghidra, `report` explains the gap and
still shows machine details. A `code` request requires pseudocode.

Tools runs one file inspection at a time. The first import can take
minutes. Ordinary catalog queries remain available. Each import uses a
private project under `Developer/Ghidra/<image-sha256>` in the profile.
Repeat the inspection to read committed SQLite changes. A changed
packaged catalog requires reconnection. Disconnecting releases the
Developer connection before waiting for the worker to close its project.

### Observe an instruction

Select the target in the console first. Replace the illustrative RVA
below with a reviewed instruction boundary from the exact executable.
Check the lookup result before starting the observation.

~~~jsonl
{"op":"lookup","rva":123456}
{"op":"observe","rva":123456,"duration_ms":5000,"max_hits":4,"until":"Drawn"}
{"op":"status"}
~~~

The coordinator checks the pinned process, creation time, module hash and
PE function range. It samples up to 16 live bytes for location provenance.
The request starts a hardware execution breakpoint for 1–10,000 ms and
1–128 hits. The host receives a readiness event once the debugger reports
ready. With `until`, the host marks the first matching `Drawn`, `Sheathed`,
`Changed` or `mark` on that token after arming. A short job may finish
before the coordinator arms a transition. `{"op":"stop"}` requests early
completion. A disconnect cancels and joins an outstanding job on graceful
tool exit. A lost client cannot supply a final cleanup report.

The final `observation` line contains the full JSON evidence, its SHA-256
over compact serialized `evidence`, and delivery status. Retain that line
with the control run. Check readiness, completion, cancellation, dropped
events, lost threads, `stop_error`, `detached`, `registers_restored` and
`cleanup_errors` independently. Missing coverage limits negative findings.
Coincident execution and a transition establish timing only. The console
receives a bounded summary if the original object is still current.

For a completed hit with confirmed cleanup and a current target,
`candlekeep` offers a draft note, image and RVA, plus any symbols and
revisions found at that location. Refresh the revision feed, review aliases
and control evidence, and attach the reviewed text to the intended symbol
with Candlekeep's `note` command. The coordinator reads the catalog
without modifying it. A binding alone never authorizes an engine operation.

## Virtual input

Use the same open connection for submission and results. First query the
available input surface. Substitute its observed generation and surface
in subsequent requests. Use the returned ticket verbatim.

~~~jsonl
{"op":"input","player":0,"action":{"kind":"state"}}
{"op":"inputResult","ticket":"<ticket>"}
{"op":"input","player":0,"surface":"<surface>","generation":1,"action":{"kind":"submit","frames":2,"commands":[{"hold":{"key":40}}]}}
{"op":"input","player":0,"surface":"<surface>","generation":1,"action":{"kind":"release"}}
~~~

Add `"notify":true` to an input request to receive an asynchronous
`event` named `input`. Match `receipt.ticket` to the queued request.
Reading the result again by ticket is safe. A disconnect discards
undelivered notices. Check the current state before taking another action.

The SDL adapter reports capabilities in the state response. Keyboard
buttons use HID usage codes. Other command forms include
`{"release":{"key":40}}`, `{"hold":{"mouse":1}}`,
`{"pulse":{"position":[32768,32768]}}`, `{"pulse":{"relative":[12,-2]}}`,
`{"pulse":{"wheel":[0,1]}}` and `{"pulse":{"text":"hello"}}`. A controller
button, axis or explicit mode request depends on a supporting provider.
No desktop or global input is sent.

Each request queues one batch of up to 64 commands for 1–600 input
frames. `max_age_ms` independently limits queue age to 1–5,000 ms
(default 1,000). The bridge retains 32 pending requests and 64 replies.
Read a ticket again to check its state. A completed reply reports the
adapter's decision. Verify the game outcome separately. Avoid resubmission
after an unknown completion. Disconnect drops queued commands and schedules
release of the client's virtual input at the SDL boundary.

### Session-local controllers

In a developer session, query each player (0 or 1) separately. Only
player 0 can inject window keyboard and pointer events. Both players
can request an independent virtual controller when the stock SDL
controller subsystem is active and the native joystick list is empty.
Check `controller.unavailable` before attaching. Native hotplug retires
the virtual controllers. No physical device is opened by the adapter.

~~~jsonl
{"op":"input","player":1,"action":{"kind":"state"}}
{"op":"input","player":1,"surface":"sdl-window","generation":2,"action":{"kind":"attach"}}
{"op":"input","player":1,"action":{"kind":"state"}}
{"op":"input","player":1,"surface":"sdl-window","generation":3,"action":{"kind":"submit","frames":3,"commands":[{"hold":{"gamepad":0}},{"axis":["left_x",12000]}]}}
{"op":"input","player":1,"surface":"sdl-window","generation":3,"action":{"kind":"detach"}}
~~~

These generation numbers illustrate a single transition. Read each
ticket before proceeding. Attach and detach invalidate old leases for
that player. Check `controller.announced`, then `controller.opened` before
submitting input. Device creation, game-side opening, layout selection
and joining a split-screen game are separate observations. Buttons use
SDL controller indices 0–20. Sticks span −32767 to 32767 and triggers
span 0 to 32767. A zero axis value cancels the current contribution.
The adapter publishes neutral state on expiry or disconnection.

## Build and test

Build Host and the optional Workbench client from the same source revision.

~~~text
cargo build --release --locked -p gatekit-host --lib
cargo build --release --locked -p gatekit-workbench --bin gatekit-dev
cargo test --locked -p gatekit-game --lib inspector::tests
cargo test --locked -p gatekit-session --lib inspector::tests
cargo test --locked -p gatekit-overlay --features visual-tests
cargo test --locked -p gatekit-host --lib
cargo test --locked -p gatekit-workbench --bin gatekit-dev
cargo run --locked -p gatekit-workbench --bin gatekit-ui -- controller-fixture
cargo run --locked -p gatekit-workbench --bin gatekit-ui -- layout-fixture
cargo test --locked -p gatekit-manager --lib cli_tests
~~~

The input bridge test reads the controller example above and checks the
requests delivered to a simulated adapter. The [layout examples](UI.md#check-layout-ownership)
print JSON receipts for two simulated mode transitions. These checks
run without a game installation. The source guide
at `crates/host/src/player/virtual_input/pad/README.md` covers separate
checks against the game's SDL binary and its public procedure list.

For a separate process and independent build of the server, build
`cargo build --locked -p gatekit-game --example inspector_fixture`.
Set `GATEKIT_INSPECTOR_FIXTURE` to the resulting executable and
`GATEKIT_INSPECTOR_SHA256` to its file digest. Run
`cargo test --locked -p gatekit-session --lib inspector::tests -- --include-ignored`.
The client checks the server process and the current protocol, rejects
an incompatible descriptor, then requests shutdown and checks its exit.
When an installed client reports an incompatible inspector protocol,
use the matching Host and tool builds and restart the selected session.

The fixtures cover channel exchange on Windows, abandoned client ownership,
semantic events, stale selections, input delivery, catalog publication
and interpretation of synthetic debugger reports. They do not establish
rendering of the console or adapter behavior in a running game.
