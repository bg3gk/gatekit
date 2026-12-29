# Inspect and operate the game UI

[Connect](DEVELOPER.md#connect-to-the-game) · [Console and JSON commands](DEVELOPER.md#query-the-controlled-character) · [Live help](DEVELOPER.md#inapi-catalog)

## Explore Noesis pages

With the keyboard pause menu open, find **Resume** in one query.

~~~text
inapi.ui.find ["GameMenu","ResumeButton","button"]
~~~

~~~jsonl
{"op":"call","name":"inapi.ui.find","args":["GameMenu","ResumeButton","button"]}
~~~

Pass the page name, element name and role in that order. Matching is
exact and case-sensitive. Use `""` to skip a field. Keep at least an
element name or role. For example, `["","ResumeButton",""]` searches
all pages and includes unclassified visuals. Specify a page when possible
to save work. The search includes hidden realized visuals. It visits up
to 512 slots at depths up to 64 and returns up to eight matches without
continuation.

Open **Inspect**. Two or more rows in `nodes` establish ambiguity. Zero
or one row only establishes absence or uniqueness when `complete` is true.
For a unique match, copy its entire `key` with **Ctrl+C** and paste it as
the sole argument of `inapi.ui.read` to check the same visual again.
Use `inapi.help ["ui.find"]` for the Rust task and error conditions.

### Browse an unfamiliar layout

Start in the main menu or in a world. In `inapi.ui.surfaces`, choose
a root from `nodes`. Pass its full `key` and offset zero to
`inapi.ui.children`. Use a returned child's key for `inapi.ui.read`.
Replace both sample keys with your own.

~~~text
inapi.ui.surfaces
inapi.ui.children [{"generation":"1","id":"2","player":0},0]
inapi.ui.read [{"generation":"1","id":"2","player":0}]
~~~

~~~jsonl
{"op":"call","name":"inapi.ui.surfaces","args":[]}
{"op":"call","name":"inapi.ui.children","args":[{"generation":"1","id":"2","player":0},0]}
{"op":"call","name":"inapi.ui.read","args":[{"generation":"1","id":"2","player":0}]}
~~~

Keep `generation` and `id` as decimal strings. The numeric `player` is
zero for a shared observation. To go deeper, call `inapi.ui.children`
on the selected child. Each listing covers up to 64 nodes. Pass a
numeric `next` as the next offset for the same key. Rows can move between
observations. Text is limited to 255 UTF-8 bytes per field and 6144 per
batch. If `complete` is false and `next` is null, the omitted part is
unknown. On `Stale`, return to the list of pages. On `Busy`, no observation
was delivered. Several nodes can have the same name, type or role.

Compare local `visibility` with `visible`, which accounts for ancestors.
The `role` field describes a surface or a recognized visual type, such
as a button. Unknown properties are null. `enabled` alone cannot establish whether
a command would succeed. The visual tree can omit offscreen list items.
The decimal string `revision` identifies the observation. The strings
`queue_micros` and `ui_micros` report the wait and UI sampling time in
microseconds. Delivery to the client takes additional time. For the
[SDK example](../../sdk/UI.md#read-noesis-pages), limits and errors,
see also `inapi.help ["ui.read"]`.

## Read a virtualized list

With the keyboard Character Panel open on Inventory, run
`inapi.ui.find ["CharacterPanel","InventoryHolder","list"]`. Check
[search coverage](#explore-noesis-pages) before choosing the list.
Pass its visual key, collection generation `"0"` and a numeric offset to
`inapi.ui.items`, even for a page outside the viewport. To recheck one
row, pass its entire `items.rows[i].key` to `inapi.ui.item`.

~~~text
inapi.ui.items [{"generation":"1","id":"2","player":0},"0",0]
inapi.ui.item [{"owner":{"generation":"1","id":"2","player":0},"generation":"3","index":0,"uuid":"12345678-1234-1234-1234-123456789abc"}]
~~~

~~~jsonl
{"op":"call","name":"inapi.ui.items","args":[{"generation":"1","id":"2","player":0},"0",0]}
{"op":"call","name":"inapi.ui.item","args":[{"owner":{"generation":"1","id":"2","player":0},"generation":"3","index":0,"uuid":"12345678-1234-1234-1234-123456789abc"}]}
~~~

Each page contains up to 32 model rows. Check `items.source` for the
schema and `items.scope` for the ordering. A filtered view can differ
from the original collection. `items.total` is null when unknown. Continue
with `items.owner`, `items.generation` and the batch's numeric `next`.
Keep both generations and the owner ID as decimal strings. A partial
page without `next` leaves missing rows unresolved.

Read the stack `count` and optional inventory `slot` independently of
the layout. Neither query scrolls or selects the row. Scrolling can
rebind a container. On `Stale`, rediscover the list.

| Field | Value | Observation |
| --- | --- | --- |
| `visual` | `{"Present":"4"}` or `{"Present":null}` | The row has a bound container, with or without an ID. |
| `visual` | `"Unrealized"` | Complete coverage found no container. |
| `viewport` | `Inside`, `Partial`, `Outside` | All, part or none of the container fits in the scroll area. Layout alone cannot prove what reached the screen. |
| `viewport` | `Hidden` | The container or an ancestor is hidden. |
| Either | `Unknown` | The reader could not establish the binding or layout. Unrealized rows have unknown layout. |

### Check coverage and contention

On Steam 27290467 the reader supports a ListBox bound to inventory
slots or a verified observable projection of those slots. It compares
up to 512 slot references in one bounded snapshot per request and
decodes only the requested rows. Up to 64 owners retain comparisons
within a tree generation. Eviction invalidates previous cursors.
Presentation checks stop after 192 visual slots and skip row contents.
An empty generic projection cannot establish its element type.
Missing sources and unsupported schemas return `Unavailable`.

The inspector adds process-wide `native_busy` counters to page replies.
Compare two samples around an isolated native read. `submitted` counts
new requests, `waiting` counts pending reads, `contended` counts admission
failures and `callback` counts busy results from the UI callback.
These counters do not authorize retrying an action.

For tab diagnostics compare `tab_page_busy` on two inspector surface
reads. Each rejected page check increments the first matching reason
among another page, keyboard focus, a modal page and a closing page.
These process totals include checks made during activation.

## Submit and verify a UI action

1. Choose one client. Save the exact arguments, including the current
   `inapi.party.controlled` result with `player` and a fresh reservation
   from `inapi.ui.key`. Keep generations, IDs, instances and sessions as
   decimal strings.
2. Submit once. If the reply is lost, redeliver the same arguments in
   the same world and session to retrieve a retained ticket. `Conflict`
   can mean a different intent used that reservation or an earlier action
   remains unresolved.
3. Pass the **returned ticket** to `inapi.ui.status` or
   [`activationWatch`](OBSERVE.md#match-a-ticket-to-its-receipt).
   `Queued` means accepted, `Pending` means dispatched and `Rejected`
   means refused before dispatch. Check the action's confirmation
   conditions below. Never use a new reservation to recover
   `UnknownCompletion`.
4. To stop a queued command or end your wait, pass the ticket to
   `inapi.ui.cancel`. Check `dispatched` even after cancellation.
   A submitted command cannot be withdrawn.

### Reveal an inventory row

In the controlled character's keyboard Character Panel, choose a
[model row](#read-a-virtualized-list). Pass its full `items.rows[i].key`,
the actor and [reservation](#submit-and-verify-a-ui-action). The Rust task
in `inapi.help ["ui.reveal"]` also needs your row key.

~~~text
inapi.ui.reveal [{"owner":{"generation":"9007199254740993","id":"4","player":0},"generation":"9007199254740994","index":4,"uuid":"01010101-0101-0101-0101-010101010101"},{"world":1,"player":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"},{"world":1,"session":"9007199254740993","id":"1"}]
~~~

~~~jsonl
{"op":"call","name":"inapi.ui.reveal","args":[{"owner":{"generation":"9007199254740993","id":"4","player":0},"generation":"9007199254740994","index":4,"uuid":"01010101-0101-0101-0101-010101010101"},{"world":1,"player":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"},{"world":1,"session":"9007199254740993","id":"1"}]}
~~~

`Confirmed` requires a container bound to that row fully inside the
list viewport. Check `dispatched` for the number of scroll requests.
An already visible row can confirm with zero. Recheck the original
model key with `inapi.ui.item` to see the current count and layout.

### Move a stack within the main inventory

Open the controlled character's Inventory tab in the keyboard Character
Panel. [Read the list](#read-a-virtualized-list) bound to the full main
inventory. For `items.scope`, use `Source` or an unfiltered `View` containing
every source row. A complete page of a filtered view cannot establish
vacancy. Finish any drag, close blocking windows and leave text fields.
Copy one row's entire `key`, its numeric `slot` and its full `count`.
Choose a different empty slot. Both slots must be in `0..=16`.
The sample moves one item at list index 4 from slot 7 to slot 16.
Save [all six arguments](#submit-and-verify-a-ui-action) together.
Replace the sample ticket with the one you receive.

~~~text
inapi.ui.move_item [{"owner":{"generation":"9007199254740993","id":"4","player":0},"generation":"9007199254740994","index":4,"uuid":"01010101-0101-0101-0101-010101010101"},7,16,1,{"world":1,"player":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"},{"world":1,"session":"9007199254740993","id":"1"}]
inapi.ui.status [{"world":1,"session":"9007199254740993","id":"2"}]
~~~

~~~jsonl
{"op":"call","name":"inapi.ui.move_item","args":[{"owner":{"generation":"9007199254740993","id":"4","player":0},"generation":"9007199254740994","index":4,"uuid":"01010101-0101-0101-0101-010101010101"},7,16,1,{"world":1,"player":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"},{"world":1,"session":"9007199254740993","id":"1"}]}
{"op":"activationWatch","ticket":{"world":1,"session":"9007199254740993","id":"2"}}
~~~

Check for `Confirmed` with `dispatched` equal to 1. The client, server
and UI must agree on the destination, empty source, unchanged owner
and remaining positions. All counts must stay unchanged. Host compares
each UI count with the client and server `Stack` components. A missing
`Stack` is valid only for a count of one.

To reverse a confirmed move, locate the same UUID
and count in a fresh list, check the old slot is empty and use the new
row key, reversed slots and a new reservation.

Compare `dispatch_micros` and `confirmed_micros` from acceptance.
`ui_micros` measures the UI checks. `client_micros` measures the client
checks and command call without the wait for the client phase. These
timings are decimal strings. Zero indicates no measurement.

### Switch Character Panel tabs

Open the Character Panel for the controlled character in keyboard mode.
Run `inapi.ui.surfaces` and replace the sample key below with the full
key of the unique `CharacterPanel` root.

~~~text
inapi.ui.tabs [{"generation":"1","id":"2","player":0}]
~~~

~~~jsonl
{"op":"call","name":"inapi.ui.tabs","args":[{"generation":"1","id":"2","player":0}]}
~~~

Inspect `nodes` in a complete response. The query covers four realized
controls, including hidden ones. A missing required binding returns
`Unavailable`. In each row, check `tab.actor` against
the UUID from `inapi.party.controlled`. Selection (`tab.selected`) and
the visibility of the matching content (`tab.content_visible`) are
independent observations. Choose an available, unselected row by
`tab.command` (`ToggleInventory`, `ToggleSpells` or `ToggleAlchemy`).
Illithid Powers (`ToggleIllithid`) is observation-only. Its
`tab.available` is always false. Use the chosen row's exact
`key` in place of the button key in the [activation commands](#resume-through-a-button).
Only `inapi.ui.tabs` establishes the binding. Subsequent searches can
return the same key for that visual.

A new request for an already selected tab is rejected with `Invalid`
and zero dispatches. For a tab, `Confirmed` requires selection and
visible content for the same controlled hero on the same panel.
See the [Rust task](../../sdk/UI.md#select-a-character-panel-tab)
or copy the inspection task from `inapi.help ["ui.tabs"]`.

### Resume through a button

Open the standard keyboard pause menu from an unobstructed HUD in an
offline game with one local player.
The Rust task in `inapi.help ["ui.activate"]` finds **Resume**, activates
it and waits for the result. To handle the receipt yourself, pass the
[unique Resume key](#explore-noesis-pages), actor and
[reservation](#submit-and-verify-a-ui-action) to `inapi.ui.activate`.
Replace the sample ticket in subsequent commands. Use `cancel` only
if you want to stop the command or the wait.

~~~text
inapi.ui.key
inapi.ui.activate [{"generation":"9007199254740993","id":"4","player":0},{"world":1,"player":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"},{"world":1,"session":"9007199254740993","id":"1"}]
inapi.ui.status [{"world":1,"session":"9007199254740993","id":"2"}]
inapi.ui.cancel [{"world":1,"session":"9007199254740993","id":"2"}]
~~~

~~~jsonl
{"op":"call","name":"inapi.ui.key","args":[]}
{"op":"call","name":"inapi.ui.activate","args":[{"generation":"9007199254740993","id":"4","player":0},{"world":1,"player":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"},{"world":1,"session":"9007199254740993","id":"1"}]}
{"op":"activationWatch","ticket":{"world":1,"session":"9007199254740993","id":"2"}}
{"op":"call","name":"inapi.ui.status","args":[{"world":1,"session":"9007199254740993","id":"2"}]}
{"op":"call","name":"inapi.ui.cancel","args":[{"world":1,"session":"9007199254740993","id":"2"}]}
~~~

`Confirmed` requires the menu to close, the HUD to return and the keyboard
UI to leave `Paused` with the same controlled character. The receipt does
not measure simulation time.

## Virtual input

Check the game's bindings and UI before choosing an action. Inspect the
keyboard recipient without sending input in Console, `gatekit-dev` or
a [Rust task](SCRIPT.md#host-owned-rust-tasks).

~~~text
inapi.input.keyboard
~~~

~~~jsonl
{"op":"call","name":"inapi.input.keyboard","args":[]}
~~~

~~~text
:task
let state = game.input().keyboard().await?;
emit(format!("{:?}", state.recipient()?));
~~~

Quick `inapi.input.*` commands close Console before running. Reopen it
to see the result. Opening Console can interrupt delivery. Use Tools
with Console closed for sequences that need uninterrupted focus.
See [Item Labels](../../sdk/examples/item-labels/lib.rs) for a native mod
that verifies the resulting labels while holding a key.

- **Window** — keep it unminimized. Background, `--hidden` and Manager's
  separate `--inactive` desktop are supported. Recheck the recipient and
  logical size after changing visibility or activation.
- **Recipient** — keyboard, mouse and pad work in the menu before world
  entry. Text needs a focused game field in a loaded world. Host checks
  the recipient again at delivery.
- **Lifetime** — quick commands, each Tools connection, each Rust task
  and each native package generation have separate watches and tickets.
  A disconnect retires that client's pending work and requests release
  of its holds and controllers. Task cancellation, replacement and exit
  do the same for that task.
- **Physical input** — commands expose only virtual state. Physical input
  can interrupt a hold. Host suppresses renderer SDL pointer warp, grab
  and raise requests until fresh foreground keyboard or pointer input
  returns control to the player.

### Operate a recipient

1. Run `inapi.input.keyboard.watch` once. Pass the whole watch to
   `inapi.input.keyboard.next` for the initial observation and keep it
   for `.stop`. An empty watch returns `Busy` to Tools. A task awaits
   the next sample.
   Each reader retains up to 16 observations. After `Changed`, stop it and
   start again. A world transition invalidates the reader.
2. With **Load Game** open and Escape bound to Back, compare the initial
   observation to a separate `inapi.input.keyboard` read. The expected
   `surface` is `LoadGame`. Pass the whole row and `{"key":"Escape"}` to
   `.send`. Use the full row when a change of focus within the widget
   must invalidate the request.
3. Keep the entire returned ticket for `.status` and `.cancel`. Delivery
   can be `Pending`, `Held`, `Released`, `Rejected` with an error, or
   `Unknown`. Never repeat an uncertain action. Check the watch and
   read independently for `MainMenu`. An edge may precede the page change.
4. To hold a key, add `"hold":true` to its action. Use `.cancel` to
   withdraw pending work or release your holds. It echoes the ticket
   on acknowledgement. Check status separately. Holds expire after 30
   seconds or on loss of authority. Stop each watch when finished.

### Choose a device and action

Opening Console can change the input device identity. To request a fresh
observation after Console closes, pass the exact widget name for keyboard
or mouse, the complete visual key for a focused text field or a disconnected
slot number for `"connect"`. Host checks that target and submits once.
Other controller actions require the full state. A stale full row always
fails. Host never retries it with a new recipient.

| Source | Input to the read and watch | Action for `.send` |
| --- | --- | --- |
| `keyboard` | No arguments | A [Key](../../sdk/rust/inapi/input/keyboard.rs) name with optional `modifiers` and `hold`. For Shift+Space use `{"key":"Space","modifiers":["LeftShift"]}`. Modifiers press in order and release in reverse. Clipboard shortcuts are rejected. |
| `mouse` | No arguments | An array of 1–16 steps. Use `{"move":[640,360]}`, `{"relative":[12,-2]}`, `{"down":"left"}`, `{"up":"left"}`, `{"double_click":"left"}` or `{"wheel":[0,1]}`. Buttons are left, middle, right, x1 and x2. End with a button down to hold. |
| `pad` | Virtual slot 0 or 1 | `"connect"`, `"disconnect"`, `{"tap":"A"}` or `{"set":{"left_x":12000}}`. A set replaces all controls. Omitted fields are neutral. Use [PadButton](../../sdk/rust/inapi/input/pad.rs) masks for the `buttons` field. |
| `focus` | Visual key from `inapi.ui.read` | A string of 1–128 printable UTF-8 bytes. Require `focused:true` for the intended player and field. Verify `field` using another UI read. |

Mouse positions use logical window units from the top left, increasing
right and down through `width - 1` and `height - 1`. Recompute points
after a resize. For a drag, move to the source, press, move to the
destination and release in one request. Wheel pairs are horizontal
and vertical steps, positive right and up. Each axis accepts −120 to
120. Check horizontal scrolling independently for the intended widget.

After connecting a virtual pad, observe a nonzero `device` and
`opened:1` before sending a sample. Opening, layout selection and joining
as a local player are separate. Layout 1 is keyboard, 2 controller and
0 unknown. Check `local` independently of the slot. Sticks span −32767
to 32767 with positive right and down. Triggers span 0 to 32767.
Disconnect explicitly after use.

### Console commands

Follow the [recipient sequence](#operate-a-recipient) for each source.
Replace sample watches, tickets, UI keys and states with the full results
from your session. Keep 64-bit fields as decimal strings.

~~~text
inapi.input.keyboard.watch
inapi.input.keyboard.next [{"session":"1","source":"keyboard","kind":"watch","id":"2"}]
inapi.input.keyboard.send ["LoadGame",{"key":"Escape"}]
inapi.input.keyboard.status [{"session":"1","source":"keyboard","kind":"ticket","id":"4"}]
inapi.input.keyboard.cancel [{"session":"1","source":"keyboard","kind":"ticket","id":"4"}]
inapi.input.keyboard.stop [{"session":"1","source":"keyboard","kind":"watch","id":"2"}]
inapi.input.mouse
inapi.input.mouse.watch
inapi.input.mouse.next [{"session":"1","source":"mouse","kind":"watch","id":"2"}]
inapi.input.mouse.send ["MainMenu",[{"move":[640,360]}]]
inapi.input.mouse.status [{"session":"1","source":"mouse","kind":"ticket","id":"4"}]
inapi.input.mouse.cancel [{"session":"1","source":"mouse","kind":"ticket","id":"4"}]
inapi.input.mouse.stop [{"session":"1","source":"mouse","kind":"watch","id":"2"}]
inapi.input.pad [0]
inapi.input.pad.watch [0]
inapi.input.pad.next [{"session":"1","source":"pad","kind":"watch","id":"2"}]
inapi.input.pad.send [0,"connect"]
inapi.input.pad.status [{"session":"1","source":"pad","kind":"ticket","id":"4"}]
inapi.input.pad.cancel [{"session":"1","source":"pad","kind":"ticket","id":"4"}]
inapi.input.pad.stop [{"session":"1","source":"pad","kind":"watch","id":"2"}]
inapi.input.focus [{"generation":"1","id":"2","player":0}]
inapi.input.focus.watch [{"generation":"1","id":"2","player":0}]
inapi.input.focus.next [{"session":"1","source":"focus","kind":"watch","id":"2"}]
inapi.input.focus.send [{"generation":"1","id":"2","player":0},"Potion"]
inapi.input.focus.status [{"session":"1","source":"focus","kind":"ticket","id":"4"}]
inapi.input.focus.cancel [{"session":"1","source":"focus","kind":"ticket","id":"4"}]
inapi.input.focus.stop [{"session":"1","source":"focus","kind":"watch","id":"2"}]
~~~

### JSON commands

Use the [same sequence](#operate-a-recipient) in `gatekit-dev`.
Keep the connection open and substitute its own watches and tickets.

~~~jsonl
{"op":"call","name":"inapi.input.keyboard.watch","args":[]}
{"op":"call","name":"inapi.input.keyboard.next","args":[{"session":"1","source":"keyboard","kind":"watch","id":"2"}]}
{"op":"call","name":"inapi.input.keyboard.send","args":["LoadGame",{"key":"Escape"}]}
{"op":"call","name":"inapi.input.keyboard.status","args":[{"session":"1","source":"keyboard","kind":"ticket","id":"4"}]}
{"op":"call","name":"inapi.input.keyboard.cancel","args":[{"session":"1","source":"keyboard","kind":"ticket","id":"4"}]}
{"op":"call","name":"inapi.input.keyboard.stop","args":[{"session":"1","source":"keyboard","kind":"watch","id":"2"}]}
{"op":"call","name":"inapi.input.mouse","args":[]}
{"op":"call","name":"inapi.input.mouse.watch","args":[]}
{"op":"call","name":"inapi.input.mouse.next","args":[{"session":"1","source":"mouse","kind":"watch","id":"2"}]}
{"op":"call","name":"inapi.input.mouse.send","args":["MainMenu",[{"move":[640,360]}]]}
{"op":"call","name":"inapi.input.mouse.status","args":[{"session":"1","source":"mouse","kind":"ticket","id":"4"}]}
{"op":"call","name":"inapi.input.mouse.cancel","args":[{"session":"1","source":"mouse","kind":"ticket","id":"4"}]}
{"op":"call","name":"inapi.input.mouse.stop","args":[{"session":"1","source":"mouse","kind":"watch","id":"2"}]}
{"op":"call","name":"inapi.input.pad","args":[0]}
{"op":"call","name":"inapi.input.pad.watch","args":[0]}
{"op":"call","name":"inapi.input.pad.next","args":[{"session":"1","source":"pad","kind":"watch","id":"2"}]}
{"op":"call","name":"inapi.input.pad.send","args":[0,"connect"]}
{"op":"call","name":"inapi.input.pad.status","args":[{"session":"1","source":"pad","kind":"ticket","id":"4"}]}
{"op":"call","name":"inapi.input.pad.cancel","args":[{"session":"1","source":"pad","kind":"ticket","id":"4"}]}
{"op":"call","name":"inapi.input.pad.stop","args":[{"session":"1","source":"pad","kind":"watch","id":"2"}]}
{"op":"call","name":"inapi.input.focus","args":[{"generation":"1","id":"2","player":0}]}
{"op":"call","name":"inapi.input.focus.watch","args":[{"generation":"1","id":"2","player":0}]}
{"op":"call","name":"inapi.input.focus.next","args":[{"session":"1","source":"focus","kind":"watch","id":"2"}]}
{"op":"call","name":"inapi.input.focus.send","args":[{"generation":"1","id":"2","player":0},"Potion"]}
{"op":"call","name":"inapi.input.focus.status","args":[{"session":"1","source":"focus","kind":"ticket","id":"4"}]}
{"op":"call","name":"inapi.input.focus.cancel","args":[{"session":"1","source":"focus","kind":"ticket","id":"4"}]}
{"op":"call","name":"inapi.input.focus.stop","args":[{"session":"1","source":"focus","kind":"watch","id":"2"}]}
~~~

## Low-level adapter diagnostics

The developer-only adapter accepts raw batches with a frame lifetime
and optional completion notices. Use it for adapter measurements with
Console closed. Its surface generation and tickets are distinct from
InAPI recipients and tickets. For gameplay use the checked commands above.

Use one connection for submission and results. Query the input surface
first. Pass the returned ticket to `inputResult`. Use the observed
generation and surface for subsequent requests and check each ticket.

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
The completed reply reports the adapter's decision. Verify the game
outcome separately. Avoid resubmission
after an unknown completion. Disconnect drops queued commands and schedules
release of the client's virtual input at the SDL boundary.

### Session-local controllers

In a developer session, query each input slot (`player` 0 or 1) separately.
Only slot 0 can inject window keyboard and pointer events. Each slot
can own one virtual controller when the stock SDL controller subsystem
is active. Check `controller.unavailable` before attaching. A package can
already own that slot. Its device stays private and attachment fails.

Native devices retain their SDL list positions ahead of virtual devices.
The adapter leaves their events and handles with SDL. Connecting or
removing a controller can change list positions and SDL player indices.
Track `controller.instance` across those changes. Check the actual local
user in the game before assuming which character a pad controls.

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
