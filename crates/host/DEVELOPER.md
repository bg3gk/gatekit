# GateKit developer sessions

Choose a task after [connecting](#connect-to-the-game). For a first run
without BG3, try the [offline replay](#offline-replay).

| Task | Start here |
| --- | --- |
| Find commands | [Catalog and live help](#inapi-catalog) · [Controlled character](#query-the-controlled-character) |
| Observe the world | [Summary](OBSERVE.md#start-with-a-summary) · [Package events](OBSERVE.md#follow-a-package-event) · [Health](OBSERVE.md#watch-ordinary-hit-points) |
| Confirm an action | [Container](OBSERVE.md#open-a-placed-container) · [Reaction](OBSERVE.md#answer-an-opportunity-attack) |
| Inspect UI and input | [Noesis](INTERACTION.md#explore-noesis-pages) · [Virtual input](INTERACTION.md#virtual-input) |
| Run Rust | [Cells](SCRIPT.md#rust-submissions-in-tools) · [Tasks](SCRIPT.md#host-owned-rust-tasks) · [Providers](SCRIPT.md#publish-operations-from-script) |
| Test a package | [Experiment](RELOAD.md#run-a-package-experiment) · [Reload](RELOAD.md#reload-in-the-running-profile) |
| Investigate a change | [Equipment](TRACE.md#inspect-equipment) · [Capture](TRACE.md#capture-from-the-game) · [Transitions](TRACE.md#investigate-one-transition) |

## Offline replay

Install GateKit Tools through Manager or extract the ZIP. From its directory, run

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

Console accepts 8 KiB per command. Script accepts 16 KiB of UTF-8 and at
most 20 KiB after JSON escaping. The live `gatekit-dev` limit is 64 KiB
per line including the line ending and 64 KiB per inspector message.

You can edit while one evaluation runs. Replies go to the submitting
editor. Losing focus releases input while keeping the panel open.
Closing it preserves accepted work and session variables.
See [background verification](UI.md#verify-a-background-console) to
check the rendered panel.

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

To press Run or Preview remotely, read the open editor again and verify the
active tab and its text. Send the current revision and the explicit mode.

```json
{"op":"action","name":"submitConsole","args":[8,"run"]}
```

Use `"preview"` to preview. A committed `consoleChanged` receipt confirms
submission only. Read `consoleState` until the editor is idle and inspect
`editor.log` or `editor.preview`. A stale revision cannot run a newer edit.
Check the current state before retrying any unconfirmed submission.

For [conflict inspection](UI.md#inspect-a-conflict), close the developer
panel and use the external console for semantic UI queries and actions.

## InAPI catalog

From a checkout with the pinned Rust toolchain and the
`wasm32-unknown-unknown` target, run
`cargo run --locked --offline -p gatekit-game --bin gatekit-package -- --inapi-catalog`.
It generates both SDK references and writes one JSON object to stdout.
Resolve links from Cargo's target directory. In a packaged kit open
`sdk/inapi.json` and resolve links from that file after building the
[SDK reference](../../sdk/README.md).

- `operations` lists built-in developer commands. Match `name`, `kind`,
  `summary`, ordered `parameters` and `output_type` to the task.
- Follow each `native` key in `methods.native` for prerequisites, examples
  and results. Follow a non-null `guest` key in `methods.wasm` for its
  asynchronous Script example. A null key means that the command supplies
  no Script example. Check the method maps for additional Rust calls such
  as `guest::HealthWatch::unsubscribe`. A method alone gives no command.
- In a connected session start with `inapi.help` for current registrations.
  A built-in with `available: null` has yet to check your target.
  If `available` is false, check `reason` and the current world. For a
  missing [package operation](OBSERVE.md#discover-a-package-operation), ask for the
  package ID explicitly to distinguish a lookup error from an absent row.
  Rediscover after a reload. Help never executes the operation.

## Query the controlled character

Choose one interface for the [world](OBSERVE.md) and [UI](INTERACTION.md)
examples. Both use the same built-in operations.

- In Console, enter a command name and an optional JSON argument array.
- In `gatekit-dev`, send one JSON object per line. Check for `error`
  before reading `result`. Keep stdin open for asynchronous work.

In the panel, follow the command list to the [SDK operations](../../sdk/rust/inapi.rs).
Tab completes dotted names. A unique match or an exact InAPI command shows
its summary. When several commands match, click the name you want.
Use **Help** beside a completion to read the conditions, errors and
examples while keeping your draft. On narrow panels use `inapi.help`.

~~~text
help
inapi.help
inapi.help ["summary"]
inapi.summary
inapi.help ["party.controlled"]
inapi.party.controlled
~~~

~~~jsonl
{"op":"call","name":"help","args":[]}
{"op":"call","name":"inapi.help","args":[]}
{"op":"call","name":"inapi.help","args":["summary"]}
{"op":"call","name":"inapi.summary","args":[]}
{"op":"call","name":"inapi.help","args":["party.controlled"]}
{"op":"call","name":"inapi.party.controlled","args":[]}
~~~

Help works in the main menu and reports `NoWorld` for operations that
need a world. Check [availability](#inapi-catalog) before using an example.
Read `output_fields` for SDK types and `json` for representation differences.
Paste `console_example` into the panel. Where available, `script` contains
a complete [Rust task](SCRIPT.md#host-owned-rust-tasks). Select it in
**Inspect** and press **Ctrl+C** to copy it into the Rust editor.

Save the [controlled character](OBSERVE.md#read-the-same-character-after-switching-control)
to track the same target after switching control.
