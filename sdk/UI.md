# Game UI and input

[SDK](README.md) · [Watch limits and recovery](INAPI.md#share-ui-observations) · [Session tasks](WORLD.md#use-input-from-wasm-at-startup)

## Read Noesis pages

Use [game.ui()](rust/inapi/ui.rs) to query shared visuals in the main
menu or in a world on the reference Steam build with one offline local user.
With the keyboard pause menu open, this native example finds **Resume**
in one request, even when you do not know the route through its parents.

```rust
use gatekit_sdk::inapi::{Error, UiKey};

fn resume_key(client: gatekit_sdk::Client) -> Result<Option<UiKey>, Error> {
    let matches = client.game().ui().find("GameMenu", "ResumeButton", "button")?;
    Ok(matches.unique()?.map(|node| node.key))
}
```

Pass exact, case-sensitive page, name and role strings of up to 255 UTF-8
bytes each without NUL. An empty string skips a filter. Supply at least
a name or role. Leave the role empty to include unclassified visuals.
Specify a page to narrow the search.
The search visits up to 512 visual slots including roots, reaches depth
64 and returns up to eight matches. Hidden elements participate. `unique()` returns
`Ambiguous` for multiple matches and `Capacity` for incomplete coverage
with zero or one match. Only a complete search can confirm absence or a
unique match. In a Wasm task, use
`game.ui().find("GameMenu", "ResumeButton", "button").await?`.

To explore the tree, set `let ui = client.game().ui();` in native Rust.
List roots with `ui.surfaces()?` and direct children with `ui.children(key, 0)?`.
Each listing returns up to 64 nodes. For more children, pass the returned
`next` offset with the same parent. An incomplete page without `next`
leaves missing nodes unknown. Names and offsets can repeat. Keep the
entire key for `ui.read(key)?`. A change in the set of roots invalidates
all keys. On `Stale`, discard the key and start again.

On `Busy`, collect the native query with the same arguments on a later
callback. Each package generation has one pending visual query. A
different query replaces it. Never wait in the callback.

Compare `visibility` with `visible` to account for hidden ancestors.
For the distinction between a default and a local literal, see
[live Visibility](#hide-and-restore-the-character-panel-decoration).
An unknown property yields `None`. Visibility alone cannot establish
actual pixels or input authority. A virtualized list can have data
items with no corresponding visual. In the Console, run
`inapi.ui.surfaces` and open `inapi.help ["ui.children"]` to walk the
tree interactively. In a running world, use
`game.ui().surfaces().await?` from a Wasm task.

## Read a row outside the viewport

Given the current list owner's `UiKey`, pass a zero-based model offset to
`ui.items(owner, 0, offset)`. Use the returned collection generation with
the same owner for subsequent pages. From a native callback, read one row
again with `client.game().ui().item(key)?` using the exact `UiItemKey` from
`batch.items`.

For Wasm, run the task from `inapi.help ["ui.item"]`. Each query returns
an independent observation. A single page covers up to 32 model rows.
Check `scope` before comparing positions, particularly after filtering.
Keep the whole row key even when a container is present. It binds the
model UUID and index to the collection generation and owner. Container
identity can survive a change of binding. On `Stale`, discard the key.

Read `visual` and `viewport` together. A `Present` container may still be
`Outside` the scroll viewport, `Partial` at an edge, or `Hidden` by its own
visibility or an ancestor. `Inside` means its full bounds fit in that
viewport. Layout cannot establish visible pixels or exclude overlap.
An unrealized row has `Unknown` layout, as does a row whose bounds the
adapter cannot verify.

Host cross-checks the container generator's item against the row's data
context. It compares arranged sizes in the scroll presenter's coordinate
system. This supports translation and positive axis-aligned scaling.
Unverified geometry, including rotation, yields `Unknown`.

The [SDK row types](rust/inapi/ui/items.rs) cover inventory stacks.
Other schemas need a verified mapping from the collection to row
identities, fields and bound visuals. Text and child order are insufficient.
Scrolling also requires evidence of how the list reveals a model object
and how its viewport clips the container.
For console queries, see “Read a virtualized list” in `docs/INTERACTION.md`
in the optional Tools distribution.

## Submit a UI action

For reveal, move, Resume and tab selection, save the exact arguments,
including the controlled character and a fresh `ui.key()` reservation.
Use a new key only for a new action. After a lost reply, recover a retained
ticket with the original arguments in the same session and world.

Use `ui.status(ticket)?` in a later native callback or
`ui.wait(ticket).await?` in a Wasm task. Never block a game thread.

| [Status](rust/inapi/activation.rs) | What to check |
| --- | --- |
| `Queued` or `Pending` | Host accepted the request or dispatched it, respectively. Wait for the outcome. |
| `Confirmed` | Check the specific effect described in each example below. |
| `Rejected` | The request failed before dispatch. |
| `Cancelled` | Check `dispatched` after `ui.cancel(ticket)`. Cancellation withdraws queued work or ends a wait. A dispatched action can still finish. |
| `UnknownCompletion` | Never repeat an uncertain action. An unresolved submission blocks further activation until positive evidence arrives or the world ends. |

## Reveal an inventory row

Open the controlled character's keyboard Character Panel. Use a ListBox
bound to that character's inventory slots or a view of them. Its row
containers must share a visible ScrollContentPresenter. Host checks the
current player, panel stack, focus and binding again in the UI phase.
Close any modal window and leave the search field before requesting a scroll.
Call `ui.reveal(row, actor, key)?` with the full `UiItemKey` from `ui.items`,
`*game.party().controlled()?` and the [reservation](#submit-a-ui-action).
For a Wasm task see `inapi.help ["ui.reveal"]`.

`Confirmed` requires the bound container to fit entirely inside the
list viewport. Check `dispatched`.
An already visible row can confirm with zero submissions. A fresh
`ui.item(row)` observation can report a different layout after further
scrolling. A change of filter, binding or owner can invalidate the key.

## Move a stack within the main inventory

Open the controlled character's Inventory tab in the keyboard Character
Panel. Use the main inventory's `Source` or an unfiltered `View` that
contains every source row. The view can have its own ordering.
Finish any drag, close blocking windows and leave text fields.
Read [the list](#read-a-row-outside-the-viewport)
and choose one row by UUID. A row can have index 4 and occupy slot 7.
Use its `slot` and full `count` independently of the visual container ID.
Both slots must be in `0..=16`. An unknown slot or an incomplete page
cannot establish vacancy. The action excludes splitting, merging,
swapping, trading, hotbar changes and transfers between inventories.

Save the selected row, destination, `*game.party().controlled()?` and
`game.ui().key()?` before calling this native function. In this example
the caller has checked that slot 16 is empty.

```rust
use gatekit_sdk::inapi::{
    ACTIVATION_CONFIRMED, ActivationKey, ActivationStatus, ActivationTicket,
    Controlled, Error, UiItem,
};

fn move_to_16(
    client: gatekit_sdk::Client,
    row: UiItem,
    actor: Controlled,
    key: ActivationKey,
) -> Result<ActivationTicket, Error> {
    let from = row.slot.ok_or(Error::Unavailable)?;
    client.game().ui().move_item(row.key, from, 16, row.count, actor, key)
}

fn check_move(
    client: gatekit_sdk::Client,
    ticket: ActivationTicket,
) -> Result<ActivationStatus, Error> {
    let status = client.game().ui().status(ticket)?;
    if status.state == ACTIVATION_CONFIRMED && status.dispatched == 1 {
        client.log("Stack moved to slot 16");
    }
    Ok(status)
}
```

Call `check_move` on a later callback. For the full Wasm task see
`inapi.help ["ui.move_item"]`. `Confirmed` requires the client, server and UI to
agree on ownership and all item positions, including the vacated source
and occupied destination. Every count must stay unchanged. Host checks
the UI count against the `Stack` component on both the client and server.
If either component is absent, only a count of one is valid.

Follow the [ticket recovery rules](#submit-a-ui-action) after a lost reply.
To move back after confirmation, read a fresh list, match the original
UUID and count in slot 16, check that the old slot is empty and use a
new row key and reservation.

## Activate Resume

Open the stock keyboard pause menu from an unobstructed HUD in an
offline world with one local player. Run this Console task once.
It uses the same [Fair action](rust/inapi/activation.rs) as a
native mod. Run `inapi.help ["ui.activate"]` for a task that also prints
the original request and ticket for recovery.

```text
:task
let ui = game.ui();
let hero = game.party().controlled().await?;
let rows = ui.find("GameMenu", "ResumeButton", "button").await?;
let button = rows.unique()?.ok_or("Resume unavailable")?.key;
let key = ui.key().await?;
let ticket = ui.activate(button, *hero, key).await?;
let result = ui.wait(ticket).await?;
emit(result.state_name());
```

The visual key identifies one button. Player zero on that key means a
shared observation. Host checks the local player's control of the chosen
character separately. The UI owner rechecks the route, the button,
its ancestors and any blocking window before using the game's command.

For [native delivery and recovery](#submit-a-ui-action) use
`ui.activate(button, *hero, key)?`. Only `Confirmed` establishes that the
menu closed, the HUD returned and the keyboard UI left `Paused` with
the same controlled hero. Simulation time is outside this observation.

## Select a Character Panel tab

Open the Character Panel on Inventory for your controlled character in
the keyboard layout. Run this Console task once to select Spellbook.
Use `inapi.help ["ui.tabs"]` for a read-only example. A native caller
uses `ui.tabs(panel.key)?` and collects a pending read on a later callback.

```text
:task
let ui = game.ui();
let hero = game.party().controlled().await?;
let pages = ui.surfaces().await?;
let panel = pages.named("CharacterPanel")?.ok_or("Panel closed")?;
let tabs = ui.tabs(panel.key).await?;
if !tabs.complete { return Err("Incomplete tab list".into()); }
let row = tabs.nodes.iter().find(|row| row.tab.as_ref().is_some_and(|tab| {
    tab.actor == hero.uuid && tab.command == "ToggleSpells" && tab.available && !tab.selected
})).ok_or("Spellbook unavailable")?;
let key = ui.key().await?;
emit(format!("{:?} {:?} {key:?}", row.key, *hero));
let ticket = ui.activate(row.key, *hero, key).await?;
emit(format!("{ticket:?}"));
let result = ui.wait(ticket).await?;
emit(result.state_name());
```

The query reads four realized controls, including hidden ones. A missing
required binding returns `Unavailable`. Inventory (`ToggleInventory`),
Spellbook (`ToggleSpells`) and Alchemy (`ToggleAlchemy`) support selection.
Illithid Powers (`ToggleIllithid`) is observation-only with `available`
set to false. The command describes the option. Use the key returned by
`ui.tabs` for selection. A visual search alone cannot establish the binding.
After `ui.tabs` binds a row, a search can return the same key while that
visual and its binding remain current.
Compare `selected` with `content_visible` for the panel character.
`Confirmed` requires both on the same panel for the same controlled hero.
A fresh request for the active tab returns `Invalid`. Use
[ticket recovery](#submit-a-ui-action) for the original request.

## Observe the main menu and change an editor option

Use the [native creation API](rust/inapi/creation.rs) with one offline
player and the keyboard UI. No controlled hero is required. Subscribe
with `game.creation().watch()?` and follow the
[page reader rules](INAPI.md#share-ui-observations).
`game.creation().read()` checks the current page independently.

Check `page` and `group` separately from `modal`. A blocking window can
appear over the same controls. The shared main menu can report player
zero. Copy the editor's player and revision from the latest observation
delivered to your package. A player number alone cannot identify a page.

The [Character Creation example](examples/character-creation/lib.rs) starts a worker on
`READY`. In Edit Appearance, click the right identity arrow and then the left
arrow. The worker compares both delivered states with separate reads and
repeats the same pair once. A hidden identity control offers no commands.

In character creation, select only a command listed in `available`.
For example, pass `NextIdentity` to the [selection example](rust/inapi/creation.rs)
when offered. Check `status(ticket)` on a later callback. `Dispatched`
means the command ran. Compare the model value in `selected` and the
localized label in `displayed` with their previous values. Use the new
revision for `PrevIdentity` when available and verify both original
values return. Never repeat a command after an unknown outcome.
This API does not start a new game or finish character creation.

## Read controls and restore a Gameplay setting

The [Controls example](examples/controls/lib.rs) uses native Rust on the reference
Steam build with one offline player, a loaded world and the keyboard layout.
Start with a cleric on the Nautiloid, outside dialogue, with Jump in the
first common action slot. In Tools send
`{"op":"call","name":"run","args":["gatekit/controls"]}`, then
[run each step by selector](WORLD.md#run-a-native-example-by-selector).

1. Show the unfiltered hotbar. Run step 1, hover Jump and run step 1
   again. `game.ui().slot(page.key, 0, 0)` resolves the selected character,
   bar type and zero-based position. Compare the prototype with the text
   copied from the slot's own open tooltip. A missing tooltip is normal.
   This query neither shows a popup nor activates the action.
2. Open inventory. Run step 2 with an empty filter, type `field52`, then
   run it again and clear the filter. The example finds the filter container
   and walks its realized children. Exact `read` distinguishes `Some("")`
   from `Some("field52")`. The placeholder is separate. Unsupported controls
   have no field value. TextBox input is limited to 255 UTF-8 bytes.
3. Open **Options → Gameplay** and scroll **Follow Flying Creatures**
   fully into view. Run step 3. After the initial observation, toggle it
   once, wait for confirmation in the plugin log and toggle it back.
   Leave the page open without further input. The example repeats the
   round trip through the bound control and releases the subscription.

`watch_check` delivers an initial observation and changes sampled by Host.
Changes between samples may merge. The control's `checked` can change
before the setting's `value`. Wait for both on the same revision, then
verify with a separate `check`. A clipped control may be readable with
`available == false`. Submit only the latest delivered observation. A
dispatch receipt alone leaves the effect uncertain. If interrupted, inspect
the option and restore its original value before leaving the page.

Only option 55 supports this toggle. These operations do not edit XAML,
set arbitrary live properties, type into fields or generate virtual input.
The watch, toggle and hotbar sample require a native client.

## Hide and restore the Character Panel decoration

The [Visibility example](examples/visibility/lib.rs) edits the live
`HeaderDecor` image under `HeaderContents`. Use a native client on the reference
Steam build, Vulkan or DX11, in a loaded world with one offline keyboard
player. Open the controlled character's panel and keep the same tab and
character until restoration. The sheet's bound `CharacterSheetPage` is
read-only. Other elements and properties are unsupported.

In Tools send `{"op":"call","name":"run","args":["gatekit/visibility"]}`.
[Run each selector](WORLD.md#run-a-native-example-by-selector) in order,
waiting for success in the plugin log.

1. Inspect the decoration above the panel. Run **N = 2**. The example
   follows unique visual children to the image, compares an initial Watch
   observation with a separate read, then requests `Some(UiVisibility::Hidden)`.
   Verify that the decoration disappears while the layout stays in place.
2. Run **N = 3**. Check that the decoration returns. The example verifies
   the restored values and stops the watch.
3. Close and reopen the panel. Run **N = 4**. The example checks that the
   old key and edit are stale and reads the new image by its own key.

To see an independent change, start a separate trial with **N = 1**
on the original package. Use a second native package with its own ID running
the same example. On the first observer's prompts, run **N = 5** (hide)
and **N = 6** (restore) on the second package. These steps use direct
reads. The first package receives both changes through its watch and
checks that the original revision is stale even after the value returns.
Run **N = 7** separately to inspect the read-only sheet.

The [native property API](rust/inapi/property.rs) follows each live
`UiKey` independently. `watch_property(key)` queues the initial state and
changes on the UI thread. Changes between samples can merge.
See [UI watch limits](INAPI.md#share-ui-observations). Drain with
`next_property(watch)` and compare the key, revision and values with
`property(key)`. On `Busy`, collect on a later callback. On a gap
(`Changed`), call `stop_property(watch)` and establish a fresh baseline.

`effective` is the resolved Visibility of this element alone. On an
editable row, `local` distinguishes a literal from an absent override.
Save the original row. Pass the latest delivered row to
`edit_property(row, value)`. An unchanged local value returns `Invalid`.
Check `property_status(ticket)` for dispatch, then verify the new state
and the screen. To restore, call `edit_property(applied, original.local)`.
Passing `None` clears an override. Replacing it with an explicit
`Some(UiVisibility::Visible)` would mask the default. Stopping the watch
does not undo an edit. On a conflict or uncertain outcome, inspect the
page again and never retry against another writer's revision or a new key.

## Send a key and verify the game's response

Build [Item Labels](examples/item-labels/lib.rs) with
`gatekit --project sdk/examples/item-labels/gatekit.toml package`.
Install the GKM in a modded profile. Use the reference Steam build offline with
one keyboard player, Left Alt bound to Show World Tooltips and loose
items near the character. Load a save, leave dialogue and keep the HUD
open. In the package log look for the same WorldTooltips page with
NameTxt absent, visible and absent again, followed by **Item Labels Ok(())**.
The native package runs once without developer mode. A different binding
or a scene without labels can prevent verification.

Call `client.game().input()` after READY. Subscribe with `watch`, read
`next` and check `keyboard()` independently before submitting. Busy on a
read means to collect it later. Check the current recipient with
`state.recipient()?`. Use `state.surface_name()?` to identify the active
widget, including a `KeyboardPage::Widget` such as GameOptions. Before
world entry the shared keyboard has local player zero. In a world the
widget must belong to the controlled local player. Gameplay denotes
the ordinary keyboard HUD. An active modal can have its own recipient.
A nonzero `state.focus` identifies a focused visual within that widget.
Discard earlier observations after a focus, page, device or world change.
Competing widgets, a closing page or uncertain focus can block delivery.
The Manager menu milestone includes the splash screen. Check the
actual UI and current bindings before choosing a key.

To [check the recipient from Tools](INAPI.md#check-the-input-recipient),
close Console first. It can block the game keyboard. In Console try
`inapi.help ["input.keyboard"]`. In a [Rust task](INAPI.md#observe-a-key-in-a-rust-task)
use `game.input().keyboard().await?`. Installed Wasm tasks use the same methods.

Use `input.tap(state, Key::Space)` for one press and release or
`input.hold(state, Key::LeftAlt)` for a sustained press. Keep the returned
ticket. Use `Key::from_position` with a supported USB keyboard usage
or use named positions. For Left Shift plus Space, use
`input.shifted(state, Key::Space, false)` after checking the binding.
For multiple modifiers, call
`input.chord(state, &[Key::LeftCtrl, Key::RightShift], Key::Right, false)`.
Distinct modifiers go down in list order, followed by the main key.
Release runs in reverse order. Set the last argument to true to hold
the entire chord. An unmapped position or a standard clipboard shortcut
can be rejected before the first press. For a hold, check
`input.status(ticket)` for Held, then
`input.cancel(ticket)` and check for Released. Cancellation before
dispatch rejects a pending press. An abandoned hold expires after 30
seconds. Delivery alone cannot establish a gameplay effect. Never
repeat an uncertain action. Use `input.stop(watch)` when finished.
Renew the watch [after a gap](INAPI.md#share-ui-observations) or on
world entry. Each package can cancel only its own input.

For a focused world text box, such as the inventory search field, pass
the latest `UiFocus` from the same visual to
`input.text(focus, "Яркая звезда над крепостью")`. Follow the ticket with
`ui.input_status`, then read the exact element's `field`. The limit is
128 UTF-8 bytes. A change of recipient during a partial write can leave
a prefix in the field. Use a fresh focus observation to send Escape.

## Use the virtual mouse

Use the shared menu or one offline keyboard player on the reference
Steam build. Keep the window visible or launch with
`gatekit run -p PROFILE --hidden --keyboard`. For a separate test desktop
use `--inactive`. Keep background windows unminimized and
[recheck the recipient and size](INAPI.md#check-the-input-recipient)
after switching visibility. Native and [Wasm](WORLD.md#use-input-from-wasm-at-startup)
packages can run without developer mode.

After READY, take `input = client.game().input()`, call
`input.watch_mouse()` and keep the returned watch. Collect a baseline
with `input.next_mouse(watch)` and compare it with `input.mouse()`.
On Busy during a read, yield and collect later. Check the recipient with
`state.surface_name()?` and verify the target in the live UI. A mod can
change the layout without changing the widget name.

`state.x` and `state.y` describe a virtual pointer in logical window
units. The top left is (0, 0) and the bottom right is
(`state.width - 1`, `state.height - 1`). X increases rightward and Y
downward. For a point in an image of the entire client area, multiply
each coordinate by the corresponding window dimension and divide by
the image dimension, rounding down. Use wide arithmetic. Render scale
and UI scaling can change the relation to a control. Read a fresh state
and recompute targets after any resize. The virtual position starts at
(0, 0) and resets on window replacement, resize or physical takeover.

For example, with a 1920×1080 window and a verified draggable control at
(400, 300), move it 60 units right and 20 up in one submission.

~~~rust
use gatekit_sdk::inapi::{MouseAction::*, MouseButton::Left};
let ticket = input.send_mouse(state, &[
    Move(400, 300), Down(Left), Relative(60, -20), Up(Left),
])?;
~~~

Send 1 to 16 actions. Every intermediate point must fit inside the
observed window. Use `Move` alone for hover, `Down(Left), Up(Left)` for a
click or `DoubleClick(Left)` for two clicks. `Wheel(x, y)` uses signed
steps from −120 to 120 per axis. Positive X scrolls right and positive
Y scrolls up. Check the current bindings and the target's scroll offset.
For example, a horizontal list that handles the game's scroll actions
can respond to X when the active bindings map `mouse:wheel_xpos` to
`UIScrollDown` and `mouse:wheel_xneg` to `UIScrollUp`. A horizontal
scroll bar alone does not establish that mapping.

Start with `state.buttons == 0`. A Down without a matching Up keeps
that button held. Check `input.mouse_status(ticket)` for Held and call
`input.cancel_mouse(ticket)` to release your buttons. Context loss,
retirement and the 30 second limit also end holds. Only the submitting
package can cancel its ticket. Check for Released, collect changes from
`next_mouse` and read the game effect separately. Delivery alone cannot
confirm a drop, click or scroll. Never repeat an uncertain request.

UI sampling can merge intermediate steps. Use `input.stop_mouse(watch)`
when finished. Renew the watch and its baseline on `Changed` or world
entry. Discard stale observations after changes to the recipient, focus,
player or device.

## Use a virtual controller

Use `client.game().input()`
in a native package or `game.input()` in a [Wasm task](WORLD.md#use-input-from-wasm-at-startup).
Both work without developer mode. The two virtual slots belong to this
game process. Each connection has one owner. A hidden game can still
switch to the controller layout. Disconnecting the last controller can
open a game prompt. If the keyboard recipient is ambiguous, show the
game for the player to respond.

1. Call `input.watch_pad(0)` for the first slot or `input.watch_pad(1)`
   for the second. Keep each watch separate. Compare the initial
   `input.next_pad(watch)` with `input.pad(watch.slot)`. Yield on Busy.
2. For an empty slot (`device == 0`), submit `input.send_pad(state,
   PadAction::Connect)` once. Observe a fresh device identity and
   `opened == 1` before sending controls. Check the current layout
   (1 keyboard, 2 controller, 0 unknown) and bindings separately.
3. A slot, a connection and a local player are different identities.
   An open device alone cannot establish that a second player has joined.
   Treat `local == 0` as unassigned or unknown. Verify player-specific
   effects against the intended recipient, for example with the
   [two local journals](#watch-two-local-journals-and-change-one-tab).
   Match the desired journal's local ID with `state.local` before
   submitting. The Host checks the full observation again at dispatch.
   An input layout change can temporarily make the recipient unavailable.

To press and release the right shoulder button once, start with a neutral
controller you own. Pass the latest matched observation as `state`.

~~~rust
use gatekit_sdk::inapi::{PadAction, PadButton};
let ticket = input.send_pad(state, PadAction::Tap(PadButton::RightShoulder))?;
~~~

For holds, use `PadAction::Set(sample)` with a complete `PadSample`.
Combine button masks with `|`, including the directional pad. Stick axes
run from −32767 to 32767, positive right and down. Triggers run from 0
to 32767. Return to neutral with `PadAction::Set(PadSample::default())`
against a fresh state or cancel the active ticket with
`input.cancel_pad(ticket)`. Replacing the sample supersedes the earlier
ticket. Holds expire after 30 seconds and release on a change of recipient,
layout, window or root UI collection. An action can open a new page and
release its own hold. Inspect the ticket before requesting cancellation.

Check `input.pad_status(ticket)` for delivery. A watch may merge short
transitions. Observe the actual game effect separately and read it back
before proceeding. Never repeat an action with an unknown outcome.
On Changed renew the watch. Across world changes discard tickets and
holds and obtain a new baseline, even when the connection persists.
Send `PadAction::Disconnect`, confirm `device == 0`, then call
`input.stop_pad(watch)`. A retired package generation loses its devices.
Other packages can observe a virtual slot but cannot take over a live
connection. A request for a previous device returns Stale after replacement.

## Watch inventory focus and capture a control frame

Build [Focus Frame](examples/focus-frame/lib.rs) from the SDK root with
`gatekit --project sdk/examples/focus-frame/gatekit.toml package`.
Install and enable the GKM in a modded profile. Launch the reference Steam build
with one offline keyboard player and the stock Character Panel.
The example uses a 1920×1080 SDR game surface and the default layout.
It starts on world entry without a developer session.

1. Open the controlled character's inventory with an empty search field.
   Keep the panel open and wait for **Ready for focus** in the package log.
2. Click the search field once and leave the keyboard idle. The example
   observes the click, captures the highlighted border, then sends one
   virtual Escape press to BG3. The search field should lose focus while
   the inventory stays open. The list of suggested filters can remain
   visible after focus clears. Click outside the list to dismiss it.
3. Check for **Focus Frame result Ok(())**. Compare the watch and direct
   read on each transition. The log records the source frames, timing,
   RGB samples and changed pixel counts for the border and an adjacent
   strip. The example also checks cancellation and stale requests.
   If dispatch wins a cancellation race, it follows the original ticket.

The [native API](rust/inapi/input.rs) observes `PART_FilterSearchBox`.
Find `FilteringContainerHolder` on `CharacterPanel` and follow its visible
children to the text box. Call `ui.watch_focus(key)` once.
`ui.next_focus(watch)` returns the initial observation and changes
sampled on the UI thread. Changes between samples may merge.
Follow the [reader limits and recovery rules](INAPI.md#share-ui-observations).
Use `ui.focus(key)` for a separate read. The shared key has player zero.
The focus row identifies the local user, controlled character, world,
input session, device and revision. A different recipient or lost
context cannot authorize the next press.

Submit `ui.input(row, UiInput::Escape)` against the exact focused row.
Use `ui.cancel_input(ticket)` to withdraw pending work. Check
`ui.input_status(ticket)` for dispatch and verify the new focus separately.
`Dispatched` means the same SDL window received both key events at the
poll boundary. Loss of that window after key-down leaves the outcome
unknown. The press never changes the system keyboard state.
Never repeat a submission with an unknown outcome. This keyboard action
stays inside the game instance. Use semantic actions for gameplay.
Split-screen testing needs independently verified player and device
routing. This adapter supports one local user only.

Keep the watch active and call `ui.frame(row, region)` with the last
delivered observation. Specify top-left coordinates and dimensions in
swapchain pixels. One capture can be outstanding per session. Collect
with `ui.read_frame(ticket)` within 1700 ms of submission, or release
with `ui.cancel_frame(ticket)`. A successful read consumes the ticket.
Capture needs a matching renderer publisher and a stable focus revision
and surface generation. The source is SDR Vulkan format 44 or DXGI
format 24. Each result contains up to 32 KiB of packed top-down RGB8
in sRGB, including UI. Check the renderer session, generation, frame,
dimensions, format and rectangle. The displayed pixels can lag the UI
observation. Recheck focus before requesting another frame and confirm
the visible change against the control. Release the watch with
`ui.stop_focus(watch)` when finished.

## Watch two local journals and change one tab

Build [Split Journal](examples/split-journal/lib.rs) from the workspace root with
`gatekit --project sdk/examples/split-journal/gatekit.toml package`.
Install and enable the GKM in a modded profile. Use the reference Steam build,
the stock controller UI and two controllers in an offline campaign.
The example starts on world entry without a developer connection.

1. Join locally with the second controller. Accept the invitation and
   finish character creation if prompted. Each player must control a
   different character. Open **Quests** in both journals.
2. Wait for **Open Inspiration for one player** in the package log.
   On either controller open **Inspiration**. When the log asks that
   player to return, go back to **Quests** on the same controller.
   Leave both journals open and both controllers idle.
3. Check for `journal no player Err(Ambiguous)`. The example checks that
   both journals are unchanged, then selects Inspiration and restores
   Quests for the player identified in step 2. Compare the two
   `journal confirmed` entries with the preceding watch and read pairs.
   The example also checks the shared page list. It leaves the confirmed
   change visible for two seconds and reads both journals again before
   restoring. The other player's character and tab must stay unchanged throughout.
4. After **Journals restored**, close one journal or disconnect a player.
   Check for `journal expired selection Err(Stale)` and
   `Split Journal result Ok(())` after the watch is released.

Use `game.split_screen().watch()` and `next(watch)` to receive the initial
pair and changes. Compare each delivery with a separate `read()`.
A page transition can temporarily make the pair `Unavailable`. Wait for
the next observation before using a new revision. Match rows by `player`
and recheck `local` and `actor`. Neither the controller index nor the
position on screen identifies a command recipient.

Pass the observed revision, the nonzero player ID and the desired
`JournalTab` to `select(SplitAction { revision, player, tab })`.
Check `status(ticket)` for dispatch and verify the actual change on
both rows. Never repeat a command after an unknown outcome. Release
the reader with `stop(watch)`. The example covers Quests and Inspiration
in local split screen only. It cannot establish network ownership or
the state of a closed journal.

## Add and remove an item in Barter

Use the [native trade API](rust/inapi/trade.rs) in a running offline
world with one local player and the keyboard UI. Open **Barter** with
a merchant. Direct Trade is observation only. The API cannot accept a deal.

Subscribe with `game.trade().watch()?` and follow the
[page reader rules](INAPI.md#share-ui-observations). Check stock separately
with `game.trade().read()` before acting. It can change while both offers
are empty. Pages exceeding 512 rows return `Capacity`.

Control the bargaining character. Other party inventories can appear alongside theirs.
Compare `character` and `trader` with the owner on each row. The inventory
slot is independent of the displayed order. The row's `price` is a quote.
Read `character_total` and `trader_total` to check the actual offers.

From the latest observation delivered to your package, copy the revision,
player and a movable row's item UUID, instance and location into a
`TradeAction`. Call `submit(action)` once. A source of `Trader` adds
the item to the trader's offer. Check `status(ticket)` separately.
`Dispatched` records the command call. Verify the move with the watch
and a separate read. Use a fresh revision with source `TraderOffer` to
return the same item. A stale revision cannot authorize another move.
Never repeat a request after an unknown outcome.

The [Trade example](examples/trade/lib.rs) starts with both offers empty.
Double-click a single item of positive value in the trader's inventory.
Choose an item without its own inventory. Wait for the example to report
the change, then double-click the same item in the trader's offer. Let it
repeat the round trip and compare both offers, inventories and gold balances.
Leave the trade open throughout.

## Follow a dialogue and request one action

Use the [native dialogue API](rust/inapi/dialogue.rs) after world entry
with one offline player and the keyboard UI. Subscribe with
`game.dialogue().watch()?` and follow the
[page reader rules](INAPI.md#share-ui-observations). Use
`game.dialogue().read()` for a separate observation. Page replacement
can produce `Unavailable`. Keep the subscription and wait for a verified
update before acting.

Keep the displayed revision with the player's choice. For example,
pass `DialogueCommand::Skip` to skip one line, `DialogueCommand::Answer(row.node)`
for a displayed answer or `DialogueCommand::Roll(RollAction::Start)` to roll.
Call this function once per explicit request.

```rust
use gatekit_sdk::inapi::{
    Dialogue, DialogueAction, DialogueCommand, DialogueTicket, Error, Game, RollAction,
};

fn request(game: Game, line: &Dialogue, command: DialogueCommand)
    -> Result<DialogueTicket, Error>
{
    let hero = game.party().controlled()?;
    if line.actor != hero.target() || line.player != hero.player {
        return Err(Error::NotControlled);
    }
    match command {
        DialogueCommand::Roll(action) if line.roll
            && line.modal == (action == RollAction::Tutorial)
            && line.check.as_ref().and_then(|c| c.action) == Some(action) => {}
        _ if line.modal || line.roll => return Err(Error::Unavailable),
        DialogueCommand::Skip if line.can_skip => {}
        DialogueCommand::Answer(node) if line.show_answers
            && line.answers.iter().any(|a| a.enabled && a.node == node) => {}
        _ => return Err(Error::Unavailable),
    }
    game.dialogue().submit(DialogueAction { revision: line.revision, command })
}
```

Check `game.dialogue().status(ticket)?`. `Pending` means queued or in flight.
`Rejected(error)` identifies a refusal. On `Unknown` or a lost reply,
do not resubmit. `Dispatched` records the command call. Before answering
after a skip, require a new revision for the same actor, player and
dialogue instance with `show_answers` and an enabled row. Hidden rows,
matching text and a reused index cannot authorize selection. For a check,
compare the subsequent roll's participant, instance and node with the
choice. Release the subscription with `game.dialogue().stop(watch)?` when done.

### Follow a skill check

Keep the answer's actor, player, dialogue instance and answer node.
Pass each delivered observation to this function before presenting the
current check to the player. `roll` alone only establishes page presence.
The localized skill and ability labels are for display.

```rust
use gatekit_sdk::inapi::{ActiveRoll, Dialogue, Error};

fn check<'a>(choice: &Dialogue, answer: [u8; 16], update: &'a Dialogue)
    -> Result<&'a ActiveRoll, Error>
{
    if update.actor != choice.actor || update.player != choice.player
        || update.instance != choice.instance || update.node != answer
    {
        return Err(Error::Stale);
    }
    update.check.as_ref().ok_or(Error::Unavailable)
}
```

Use `check.action` to present the available command. With `None`, keep
observing. A tutorial can appear **after** the first roll observation.
When following a first-time check with a tutorial, observe the modal and
its dismissal before requesting Start. Phase numbers alone grant no action.

| Requested `RollAction` | Required observation | What to look for on the watch |
| --- | --- | --- |
| `Tutorial` | Phase 1 with the blocking tutorial | A later revision with `modal == false` and `Some(RollAction::Start)` |
| `Start` | Phase 1 with Start available | The game leaves the start phase |
| `Accelerate` | Phase 3 with acceleration available | `skipped` and a result for this same check |
| `Continue` | Phase 5 with a result and Continue available | The next dialogue node for the observed outcome |

For an ordinary roll, omit Accelerate. At the beginning of phase 3
the game can briefly offer Accelerate before disabling the binding.
For a first-time check watched from the start, wait for the transition
from no action in phase 3 to Accelerate. If that transition is missed,
let the roll finish. A stale request must never advance the next phase.

Read `check.result` from the watch. Show the game's `total` and `success`
alongside `check.difficulty`. A separate `read()` can confirm the state.
The keyboard adapter leaves the check unavailable if the result byte
has its high bit set. Its signed interpretation remains unverified.
Keep the result on screen until the player chooses Continue. No command
here requests a reroll or spends Inspiration. On lost confirmation,
recheck the state without repeating a request or choosing a later action.
