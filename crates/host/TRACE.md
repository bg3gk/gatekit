# Trace a change across game events

[Developer sessions](DEVELOPER.md) · [Connect](DEVELOPER.md#connect-to-the-game) · [Live help](DEVELOPER.md#inapi-catalog)

## Inspect equipment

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

## Capture from the game

In a live session, choose one capture request. Replace `<returned ticket>`
in the following status query with the ticket from that command.

```jsonl
{"op":"call","name":"capture","args":["shot"]}
{"op":"call","name":"captureStatus","args":["<returned ticket>"]}
{"op":"call","name":"capture","args":[{"kind":"gif","duration_ms":5000,"fps":10}]}
{"op":"call","name":"captureStatus","args":["<returned ticket>"]}
{"op":"call","name":"capture","args":[{"kind":"series","duration_ms":5000,"interval_ms":100,"size":"1280x720","gif":true}]}
{"op":"call","name":"captureStatus","args":["<returned ticket>"]}
```

| Short name | Default | Schedule options |
| --- | --- | --- |
| `shot` | One full-size PNG | None |
| `gif` | Five seconds at 10 fps inside 1280 × 720 | `fps` from 1 to 100 and `duration_ms` |
| `series` | Five seconds of full-size PNGs at 500 ms intervals | `interval_ms` and either `duration_ms` or `count`. Add `"gif":true` for a replay of the same frames. |

Use 1–60,000 for durations and intervals in milliseconds. Keep the
schedule within one minute and 1,000 samples. Set `size` for a bounding
box. To select a renderer surface, pass `"presented":true` and optionally
a positive `generation`. The observer chooses the session directory.
Paths and isolated layers are unavailable here.

Only a successful command submits the capture. Failure releases its
reservation. Event callbacks and offline replay cannot submit captures.
Check for `queued`, `accepted`, `published` or `failed`. A published GIF
can be partial. Inspect `result.complete`, `result.missed_intervals` and
any error or warning. Status expires when the slot is reused. Use a
new ticket for another session.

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

For [operation evidence](../candlekeep/README.md#read-observations-and-reviews),
use `tools subjects NAME` to find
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
with [Candlekeep's `note` command](../candlekeep/README.md#record-a-finding).
`gatekit-dev` reads the catalog without modifying it.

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

The input bridge test reads the [controller example](INTERACTION.md#session-local-controllers) and checks the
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
