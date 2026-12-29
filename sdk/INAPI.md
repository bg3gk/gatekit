# Try InAPI in a running game

[SDK](README.md) · [World examples](WORLD.md) · [UI and input](UI.md) · [Publish an extension](EXTENSIONS.md)

In a running developer session, press **Ctrl+Shift+F12** and run
`inapi.summary` in Console to inspect your character without reloading.
Use the reference Steam build, Vulkan or DX11, offline with one local player.
For a new session launch a modded profile with
`gatekit run -p PROFILE --develop` and enter a world.

## Inspect the character you control

From the separate Tools directory run `.\gatekit-dev.exe PROFILE` with
the full profile path. No checkout or `--candlekeep` argument is needed.
Tools reads its bundled `data/catalog.jsonl` when present. Keep `cells/`
beside the executable and the connection open for Rust compilation.
Install the pinned toolchain and `wasm32-unknown-unknown` through rustup.

Paste this into **Script** and choose **Run**. Check `tasks` in the
command tab for output or errors.

~~~text
:task
let summary = game.summary().await?;
emit(summary.to_string());
let target = summary.hero?.target();
let view = game.inspect(target, None).await?;
emit(view.to_string());
~~~

Expect the world, player, character UUID, ordinary HP, position and nearby
counts. The second read checks control again and identifies the instance.
[Inspect further pages](WORLD.md#inspect-the-hero) if you see *More sections*.
Mods can publish sections. An error in a section leaves its value unknown.

## Discover operations

| Question | Where to look |
| --- | --- |
| What is registered now? | Run `inapi.help` in Console for built-ins and live extensions. In `gatekit-dev`, send `{"op":"call","name":"inapi.help","args":[]}` on one line. Try `"args":["summary"]` for details. For mod operations follow the returned `gatekit_dev` request. Rediscover after reload. |
| What does this SDK ship? | In the SDK archive search `sdk/inapi.json` for an `operations` entry by name. Check `console_example`, `native` and `guest`. A null `guest` gives no task mapping for that command. Resolve method names in `methods.native` or `methods.wasm` after [building rustdoc](README.md#browse-the-rust-api). |
| Where is the contract defined? | Follow `OPERATIONS` in [the SDK source](rust/inapi.rs) to each built-in's declaration, conditions, examples and errors. A mod defines its own [extension contracts](EXTENSIONS.md). Neither source files nor the generated index establish current availability. |

[Choose native or Wasm](README.md#read-the-controlled-character) for world reads.
An installed [session task](WORLD.md#use-input-from-wasm-at-startup) can
observe UI and use input before a world exists, without developer mode.

## Check the input recipient

Before loading a save, open **Load Game** and confirm that Escape is
bound to Back. In Console run `inapi.input.keyboard` to identify the
recipient. Quick input commands close the panel. Reopen Console to read
the result. If `surface` is `LoadGame`, try
`inapi.input.keyboard.send ["LoadGame",{"key":"Escape"}]` once.
Host closes Console and checks the exact widget name again. Read
`inapi.input.keyboard` separately to verify the return to `MainMenu`.

From Tools use `{"op":"call","name":"inapi.input.keyboard","args":[]}`
with Console closed. Run `inapi.help ["input.keyboard.watch"]` for a
watch example. Use `.next` for an observation and `.stop` to release
the reader. Check `.status` or request `.cancel` with the entire ticket. Keep
the same connection. Each task and Console have their own tickets.
The [Item Labels](UI.md#send-a-key-and-verify-the-games-response)
native mod holds a key and checks the resulting labels. With the game
in the background, parked by `--hidden` or on a separate `--inactive`
desktop you can also
[operate the in-game pointer](UI.md#use-the-virtual-mouse) and
[connect a virtual controller](UI.md#use-a-virtual-controller).

Use `gatekit hide -p PROFILE` and `gatekit show -p PROFILE` to switch
visibility on the interactive desktop. Read the recipient and logical
window size again after either command. A resize invalidates coordinates.
Keep the game window open and unminimized. Host resolves the renderer
on its own window thread. A change in window activation can invalidate
the observation. Recheck the game surface, player and field focus before
acting. Delivery does not guarantee the current bindings will respond.

## Share UI observations

For native [character creation](UI.md#observe-the-main-menu-and-change-an-editor-option),
[trade](UI.md#add-and-remove-an-item-in-barter) and
[dialogue](UI.md#follow-a-dialogue-and-request-one-action), use one page
reader per source and package generation.

1. Call `watch()?` once. On later callbacks, `next(watch)` consumes the
   initial observation and subsequent changes. Changes between UI samples
   can merge. Use `read()` for an independent observation.
2. On `Busy`, return to the game and collect on a later callback. The reader
   may be occupied or have no update yet. `Ok(None)` means no supported
   page was observed. An error leaves the page state unknown.
3. Call `stop(watch)` when finished. On `Stale`, rediscover the source
   before starting another watch.

Host samples a requested property or field focus once per live `UiKey`
in each UI pass. Subscribers share the snapshot and drain independently.
The same package can observe several keys. Keep one watch per key and
package generation. An unrelated read or watch does not redirect a
pending reply. Collect each read with its original key.

| Resource | Limit and recovery |
| --- | --- |
| Property or focus targets | 32 distinct keys per source. Only supported visuals can return a state. Release an unused watch and collect pending reads to free a key. |
| Readers and reads | 128 simultaneous owner and target pairs per source, including outstanding reads. A read and a watch on the same pair share a slot. |
| Reader history | 16 observations including the initial sample. On `Changed`, stop that watch and start a new one. Other readers keep their positions. |
| Completed reads | Host keeps up to 128 recent delivery records outside active readers. A newer observation or pressure on the target or delivery cache can invalidate a revision. Read again on `Stale` before planning a new action. |
| Dispatch | One queued action per source. Up to 128 owners with receipts per source, each retaining the last 16 tickets until retirement, source loss or world change. A pending result cannot be evicted to admit another action. |

The reader, delivery and ticket limits apply separately to each page
source above, split screen, checks, keyboard, mouse and each virtual
controller slot. These sources identify their own targets. A competing
input to a focused text box, pointer or controller can fail even with a
current row.

Collect an outstanding operation before starting another on the same
key. `Capacity` rejects the new request
without cancelling existing subscriptions. Stop unused watches, drain
replies and release owners with outstanding ticket histories as needed.
Keep the original ticket to check dispatch even after switching keys.
After `Unknown` or a lost receipt, verify the current state independently.
Never replay a possible write. Discard old keys and watches on world change.

## Observe a key in a Rust task

With **Load Game** open, verify that Escape closes it in your bindings.
Run this task from Tools with Console closed. It subscribes before pressing
Escape, reports the first observed change and reads the recipient again.

~~~text
:task
let input = game.input();
let watch = input.watch().await?;
let before = input.next(watch).await?;
if before.recipient()? != KeyboardPage::LoadGame {
    return Err("Open Load Game first".into());
}
let ticket = input.tap(before, Key::Escape).await?;
let changed = input.next(watch).await?;
emit(format!("{:?} {:?}", input.status(ticket).await?, changed.recipient()?));
emit(format!("{:?}", input.keyboard().await?.recipient()?));
input.stop(watch).await?;
~~~

An edge can arrive before the page changes. Only a separate observation
of Main Menu confirms the return. If a change never arrives, check the
task and the live UI, then cancel the task. Never repeat an uncertain
press. Keep the task alive for delivery. Cancellation, completion or
replacement withdraws its pending input and releases held controls.
Installed session and world tasks can use the same input methods. Keep
tickets with their original task and acquire a new watch on world entry.

## Watch a change and remove a rule

Start with [Reputation](examples/reputation/README.md#build-and-run)
enabled and a fresh score. Leave other providers of these operations
and other score modifiers disabled. Unrelated mods can stay active.
These fictional guild points live in memory. BG3 approval stays unchanged.
Keep control of the same character throughout.

1. Run `inapi.help ["gatekit/reputation/read",1]`. Run its `console_example`
   and match the queued ticket to the `extension` result. Expect `value`
   and `revision` zero. Replace `read` in the help command with each
   operation below to get its own example.
2. In the `written` example for `inapi.event`, substitute `uuid` and
   `instance` from the read. Keep the event's token and world. Wait for
   `Ready` before making a change.
3. Run the [complete Rust rule](examples/reputation/transform.txt) in
   **Script**. Confirm `sample/rule` in `tasks`. During `change` it proposes
   six extra points before the write. This synchronous Transform cannot
   suspend or query the game.
4. In the `change` example copy `world`, `uuid`, `instance` and `revision`
   from the read. Send `"amount":12` and `"key":"1"` once. Match the
   `Fact` key and provider ticket to `result` for that key. Expect
   `decided` 18 and `applied` 1. Run `read` again for 18 at revision 1.
5. Run `cancel-task ID GENERATION` with the rule's current pair from
   `tasks`. Repeat step 4 with the fresh revision and key `"2"`.
   Expect a change of 12 and a score of 30 at revision 2. Stop delivery
   with `inapi.unevent`. Removing a rule leaves previous writes intact.

## Apply and remove a game effect

In a test profile, [Runtime Status](WORLD.md#runtime-status-example)
uses [native Rust](examples/runtime-status/flow.rs) to subscribe before
granting +2 Intelligence. Compare the Story event with a fresh server
read. Remove the instance, verify the original score and unsubscribe.
This Cheat leaves the definition registered until process exit.
The CLI triggers the package. Only native Rust exposes `status_request`.

## Check the phase and outcome

- Read characters after world entry. Discard targets on world exit.
  A listed operation can still reject a particular target.
- For [keyboard dialogue](UI.md#follow-a-dialogue-and-request-one-action)
  watch the native UI before skipping one permitted line. Choose an enabled
  answer by node. Match the [check](UI.md#follow-a-skill-check) to the
  actor and dialogue. Start the roll only on request. Accelerate its
  animation separately when permitted. Read the game's result and wait
  for the player's decision to continue.
- On `Busy`, yield to the game. On a gap, renew the subscription and
  establish a fresh baseline. On `Stale`, rediscover the target. A lost
  reply leaves the outcome unknown. Check the same target independently
  and never replay an uncertain action.
