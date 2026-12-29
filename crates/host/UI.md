# Semantic UI

## Inspect a conflict

[Connect `gatekit-dev`](DEVELOPER.md#connect-to-the-game) to an interactive
test profile. In the foreground game press **Ctrl+Shift+F10** to open
the conflict inspector for player 0. A preview needs a live conflict
with alternatives. The two in-game panels are mutually exclusive, so
send the requests through `gatekit-dev`.

Hidden and inactive launches disable the hotkey. You can still open the
[developer console programmatically](DEVELOPER.md#console-state).
Offline replay has no `ui` operation.

List published surfaces, query one control and list the panel commands.
The optional selector on `list` filters up to 64 results. Use a returned
node ID with `parent` or `within` on this revision.

~~~jsonl
{"op":"call","name":"ui","args":[{"op":"surfaces","player":0}]}
{"op":"call","name":"ui","args":[{"op":"query","player":0,"surface":"conflicts","selector":{"key":"record"}}]}
{"op":"call","name":"ui","args":[{"op":"list","player":0,"surface":"conflicts","selector":{"role":"Command"}}]}
~~~

For a preview, query the next alternative. Proceed only if `enabled` is
true and `parameter` is present.

~~~jsonl
{"op":"call","name":"ui","args":[{"op":"query","player":0,"surface":"conflicts","selector":{"key":"preview.next"}}]}
~~~

Replace `STAMP` and `PARAMETER` with the returned `stamp` and `parameter`
strings. The action requires the same revision, then asks for a later
observation of that exact preview.

~~~jsonl
{"op":"call","name":"ui","args":[{"op":"invoke","player":0,"surface":"conflicts","stamp":"STAMP","selector":{"key":"preview.next"},"action":"activate","expected":{"key":"preview","command_parameter":"PARAMETER"},"updates":120}]}
~~~

Replace `"1"` with the returned ticket string.

~~~jsonl
{"op":"call","name":"ui","args":[{"op":"ticket","player":0,"id":"1"}]}
~~~

The provider can navigate with `previous` or `next` and inspect alternatives
with `preview.previous` or `preview.next`. The status nodes `record` and
`preview` expose the current IDs as `parameter`. Match these IDs with
`command_parameter` in a selector. The root `conflicts` carries the panel
caption. Logical commands have no individual screen coordinates. Only the
player can open the panel, save or reset a preference through the panel.
Semantic commands never send a key, move the mouse or change focus.

## Read the result

A successful line commits at most one request. A failed line discards it.
Only direct console lines may submit actions. A query requires exactly
one match. Missing, ambiguous, unknown
property, unsupported action, disabled and stale results have separate
meanings. An omitted property is unknown. Prefer stable keys to text.

| Ticket state | Evidence |
| --- | --- |
| Accepted | A request for this player, panel generation, provider and revision entered the queue. |
| Dispatched | The UI owner took the request once. |
| Applied | The worker returned a matching page and the active panel accepted its caption. |
| Observed | A newer published page also matched the requested condition. |
| Failed | Inspect `reason.kind` and any `reason.detail`. A missing acknowledgement or observation can leave completion unknown. |

After dispatch, the first matching publication on a newer revision counts
even if the condition disappears before the provider replies. `Observed`
requires both a successful reply and a match. Its `sample` identifies
the update that published the matching page. Reading a ticket or handling
input cannot refresh it. Its `update` records when both facts were known.
A match alone cannot establish cause. Query the surface for current state.

The request window is 1–1,024 updates of this panel's UI dispatch loop.
Updates are independent of rendered frames. While a response is pending,
the panel withholds the previous page from queries. Closing or rebuilding
the panel cancels outstanding work. The last update in the window counts.
Expiry before dispatch gives `Expired`. After dispatch, expiry without
confirmation gives `UnknownCompletion` and blocks further actions on this
player's surface until a new generation appears. Requery after a change
and never replay a stale action blindly. The session keeps up to 64 receipts.

The `GateKit` authority reports Host panel state only. Ask for
`{"op":"call","name":"ui","args":[{"op":"active","player":0}]}` to see which
panel explicitly reports keyboard ownership. An unfocused console remains
queryable by surface name but relinquishes keyboard ownership. Its
`console` surface exposes the displayed `status`, `input`, `output`,
`toolbar`, `preview` and `hints` as read-only controls. For both full
drafts, selection, dialog and programmatic editing, use
[`consoleState` and `setConsole`](DEVELOPER.md#console-state).
Pass a prior `stamp` to `query` or `list` to require the exact
revision. For an action the optional `state` property can be `"present"`
(default), `"absent"`, `{"visible":true}` or `{"selected":false}`. Both
boolean values are supported for visibility and selection.

### Verify a background console

Launch an isolated developer session with `--inactive --mute`. Use
`setConsole` with the current revision to open a multiline draft containing
both Latin and Cyrillic text. After the matching completion, query the
editor by name and compare its visible input with the draft. Keep the
test text short enough to fit the viewport.

~~~jsonl
{"op":"call","name":"ui","args":[{"op":"active","player":0}]}
{"op":"call","name":"ui","args":[{"op":"query","player":0,"surface":"console","selector":{"key":"input"}}]}
{"op":"call","name":"consoleState","args":[]}
~~~

With no keyboard owner, expect `UI Missing` from `active`. The named
surface remains readable. Compare its input with the editor text and
check the caret as a byte offset in UTF-8. On each renderer, compare
the reported bounds with a capture of the game frame. After closing
the panel, verify the new revision and its absence in a fresh frame.

To check independent drafts, keep the command and edit the script tab
while the panel is open. Replace `1` with the current revision.

~~~jsonl
{"op":"action","name":"setConsole","args":[1,true,{"tab":"script","text":"let label = \"Щит\";\nlabel.len()","selection":[19,13]}]}
~~~

Close and reopen without supplying text, using the latest revision each
time. Read `consoleState` again. Both drafts, the active script tab and
the reversed selection of `Щит` should persist. Check that the script
has unsaved changes and that the edit neither ran code nor saved a file.
Test changes of focus and window size separately in an interactive session.

## Sample shared game controls

Use one developer connection to a Host with a shared UI provider. Request
a sample while the desired view is visible. Wait for the matching sample
number in `surfaces`, then substitute its surface ID for `SURFACE`.
Background sessions also support sampling.

~~~jsonl
{"op":"call","name":"ui","args":[{"op":"sample","player":"shared"}]}
{"op":"call","name":"ui","args":[{"op":"surfaces","player":"shared"}]}
{"op":"call","name":"ui","args":[{"op":"list","player":"shared","surface":"SURFACE"}]}
{"op":"call","name":"ui","args":[{"op":"snapshot","player":"shared","surface":"SURFACE"}]}
~~~

Open inventory and issue a new `sample` request. Once `surfaces`
reports the new sample, compare against the retained baseline. Replace
`STAMP` below with the previous `snapshot` response's `stamp`.

~~~jsonl
{"op":"call","name":"ui","args":[{"op":"diff","player":"shared","surface":"SURFACE","from":"STAMP"}]}
~~~

Each successful `sample` requests one observation per listed provider.
An empty list of surfaces means no matching reply is available. A reply
with `available=false` means the provider could not observe a complete
root. A failed command leaves the previous request intact.
Disconnecting, entering or leaving a world retires the sample and its
generation. Keep one baseline per console. A failed line cannot replace
a successful baseline. Changing the connected client invalidates the
baseline even when its successor connects immediately. A diff compares up to 64
changed node IDs on the same provider, surface and generation. For a
provider with stable top-level IDs, inserting a `CharacterPanel` among
unchanged pages should produce one addition. Repeated names such as
`ScreenFade` must stay distinct. Samples cannot prove object continuity.

A collection of the root and visible direct `FrameworkElement` children
describes only the sampled tree. It cannot
activate a control, establish final pixels or assign a page to a local
player. Its input mode remains `unobserved` even when a page name
suggests a controller layout. The retail explicit input-mode adapter
remains unavailable. Offline menus carry the `Fixture` authority.
Static declarations and rendered markers have no action permission.

## Check a dialogue answer

### Retail view model

A visible `Dialogue` or `Dialogue_c` page cannot establish the answer set.
The built-in `gatekit.dialogue` provider works without mods or story tools
on the supported retail images in developer mode. Request a shared sample
on one continuous connection as above. Its `providers` list reports
registration. Require a matching entry in `surfaces` before reading it.
If unavailable, look for a `UIObservation` event in the `results` response.
A missing tree is inconclusive, including in a menu, during loading or
when multiple player or dialogue registrations make selection ambiguous.

~~~jsonl
{"op":"call","name":"ui","args":[{"op":"sample","player":"shared"}]}
{"op":"call","name":"ui","args":[{"op":"surfaces","player":"shared"}]}
{"op":"call","name":"ui","args":[{"op":"list","player":"shared","surface":"gatekit.dialogue"}]}
{"op":"results"}
~~~

Use a unique `Answer` key from that snapshot. Each key is the lowercase
SHA-256 of the UTF-8 BodyText bytes, excluding the terminator. Preserve
markup. Keep the skill prefix and answer numbers separate from the body. The
digest identifies text within this observation. It cannot establish the
graph node, the speaker or a particular dialogue resource. Read the
`AnswerState` key, then replace `STAMP` with that response's `stamp` and
`ANSWER_KEY` with the digest from the list. If the revision has changed,
request a fresh sample. Inspect `enabled`, `selected`, `visible` and
`parameter` independently.

<!-- retail answer inspection -->
~~~jsonl
{"op":"call","name":"ui","args":[{"op":"query","player":"shared","surface":"gatekit.dialogue","selector":{"role":"AnswerState"}}]}
{"op":"call","name":"ui","args":[{"op":"query","player":"shared","surface":"gatekit.dialogue","stamp":"STAMP","selector":{"role":"Answer","key":"ANSWER_KEY"}}]}
~~~

- The `Dialogue` key contains the local world generation and client
  instance number. Reacquire after each change. Every explicit request
  starts a new generation for this surface, even between identical reads.
- `AnswerState` distinguishes `hidden`, `empty`, `disabled` and `listed`.
  `shared` takes precedence when `ContinueAnswer` aliases a list item.
  Compare their sample-local `parameter` tokens. Hidden or shared rows
  can still be enabled or highlighted. A matching digest can occur twice.
- A false ShowAnswers excludes the list and its entries. A true value
  leaves effective visibility unknown. An omitted field means unknown.
  None of these observations establish foreground, local input ownership
  or permission to select a reply.

The inspector worker checks the current local Host world, the selected
character's active dialogue and the independent client registry and
instance. Two bounded copies must agree, including object identities.
This is a sample without the UI lock. It can miss intermediate changes.
The event reports reader calls, copied bytes and elapsed microseconds.
The client reader stops at 16,384 calls or 8 MiB per request.

### Active-surface fixture

The following offline fixture checks a stronger observation. Run
`cargo test --locked --offline -p gatekit-host --test ui_answers`.
The [Rust test](tests/ui_answers.rs) selects a player and an explicitly
active surface in the registry and inspects one immutable revision. The fixture key
`operation/2` represents the expected resource and instance. The answer
key is a localization handle for a question on Volo's research progress.
The fixture publishes a snapshot-local command parameter for each
object, independent of the localization handle. A separate continue
control can point to the very same object as a list entry during speech.

Check uniqueness before filtering for enabled state. A highlighted row,
a matching caption in history or a separate continue control does not
identify an available answer. Reacquire the observation on any change of
player, scene, instance, surface generation or answer collection. The
result grants no input or command authority. A retail action would
also need verified player ownership and revalidation of the current
instance, answer and effective control state at the UI boundary.

## Check layout ownership

Run the two offline examples from the workspace root.

~~~text
cargo run --locked --offline -p gatekit-workbench --bin gatekit-ui -- controller-fixture
cargo run --locked --offline -p gatekit-workbench --bin gatekit-ui -- layout-fixture
cargo test --locked --offline -p gatekit-host --test mode_proof
~~~

Each example prints one JSON receipt with `authority: "Fixture"` and a
null renderer. Append `--receipt FILE` to save a new copy in an existing
directory. An existing file is never replaced. Both examples run in
memory without opening a game profile or sending input to Windows.

The controller receipt pairs a mode request with the active menu for
the same local player, frame and generation. Compare the keyboard and
controller keys, the observed command result and the restored layout.
The layout timeline shows automatic switching, a temporary lock, clicks
and wheel delivery under that lock, then the next switch after release.

For an engine adapter the Host creates a [registration](src/input/review.rs)
for one router, renderer, executable, module and operation. Selecting
a layout and locking it before device arbitration are distinct operations.
Each needs a matching read and an owned action with conditional release.
The package sees the evidence references and revisions in its receipt.
Withdrawing either selection or retiring the adapter invalidates all
copies of its origin. Losing authority during a mutation leaves completion
unknown and blocks a retry.

The [device observations](../live-provider/UI.md#device-consumers-and-layout)
do not establish an owned transition and release for either renderer.
These operations remain unavailable in BG3.
