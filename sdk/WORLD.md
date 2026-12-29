# Characters, combat and saves

[SDK](README.md) · [Live Console](INAPI.md) · [UI and input](UI.md)

## World and storage events

After `WORLD_ENTER` returns, [select a character](README.md#read-the-controlled-character).
Use `health()`, `position()` or both with `snapshot()`. In Console try
`inapi.help ["character.snapshot"]`. Every load starts a new generation,
even for the same slot. Check [storage capabilities](#storage-examples)
before subscribing to save events.

### Run a native example by selector

Enable the example's GKM in a modded profile, launch with `--develop`
and enter a local world. Discover the package first.
For example, use `run ["gatekit/party-world"]` in Console or send this line
to `gatekit-dev PROFILE` from Tools with the full profile path.

~~~json
{"op":"call","name":"run","args":["gatekit/party-world"]}
~~~

Check the target's `package`, `revision`, `session`, `generation` and `world`.
Substitute the whole target (inside `result` in Tools) for `TARGET` and
one numeric selector for `N`. Use `run [TARGET,N]` in Console or send
these lines in Tools.

~~~text
{"op":"action","name":"run","args":[TARGET,N]}
{"op":"results"}
~~~

Match the ticket to the `run` record. Delivery only confirms the callback
returned. Follow the example's instructions to read or flush its
`plugin.log` and check the effect. Never replay an uncertain action.

## Read a game summary

This native reader logs the world summary, then reads the original
character again even if the player has switched control.

```rust
fn inspect(client: gatekit_sdk::Client) -> Result<(), gatekit_sdk::inapi::Error> {
    let game = client.game();
    let summary = game.summary()?;
    client.log(&summary.to_string());
    let target = summary.hero?.target();
    let fresh = game.snapshot(target)?;
    client.log(&format!("{} has {}/{} HP", target.uuid(), fresh.current, fresh.maximum));
    Ok(())
}
```

For a Console script or [Wasm task](#run-a-wasm-task-on-world-entry),
use `let summary = game.summary().await?;` and
`let fresh = game.snapshot(summary.hero?.target()).await?;`.
Run `inapi.summary` in Console or `inapi.help ["summary"]` for live help.

Check `hero`, `health`, `position` and `nearby` for individual errors such
as a missing selection or component. Only ordinary HP is included.
The hero and properties share a revision. Nearby has its own revision.
`NoWorld` means there is no active world. Discard stale results and targets.

The [nearby search](#nearby-characters-and-containers) covers a 15 metre
sphere around the hero and excludes the hero. It returns at most eight
rows, reserving space for the nearest container with a nonzero UUID when
one exists. Inspect `total` and `truncated()` on a successful section.
Only a successful zero count means no matches in scope. Use
`summary.containers()?` for saved targets. Proximity alone says nothing
about whether a player can open a container.

### Read published sections

Use the publisher's [badge declaration](EXTENSIONS.md#publish-a-summary-section)
with `badges::SECTION.read_summary(&summary)`. Compare revisions only within
one world and registration token. `age_micros` measures time since publication.

| Result | Check |
| --- | --- |
| `Capacity` in `summary.sections_error` | The four-section preview omitted entries. [Inspect the hero](#inspect-the-hero) before concluding one is absent. |
| `Unavailable` | Check `summary.sections` for a registered provider. Revision zero means no matching sample. An explicit unavailable publication has a nonzero revision. |
| `Stale` | Check for a publication about another character after changing control. |
| `Conflict` | Compare schema and contract generation. |

### Inspect the hero

Copy the complete `hero` object from `inapi.summary` into the argument
array of `inapi.inspect`. When `next` is
an object, pass it as the second argument alongside the same hero.
Stop at `null`. See `inapi.help ["inspect"]` for the command and Rust script.

This native reader starts a fresh list, including the sections in the preview.
It needs no publisher names or dependencies. Each page checks control and
samples the same world, UUID and instance again.

```rust
fn inspect_hero(client: gatekit_sdk::Client) -> Result<(), gatekit_sdk::inapi::Error> {
    let game = client.game();
    let target = game.summary()?.hero?.target();
    let mut after = None;
    loop {
        let view = game.inspect(target, after)?;
        if after.is_none() {
            client.log(&view.to_string());
            for source in view.components() {
                client.log(&format!("{} — {} {:?}", source.source, source.description, source.error));
            }
            for op in view.operations() {
                client.log(&format!("{} — {}", op.name, op.conditions));
            }
        }
        for section in &view.page.sections {
            let schema = &section.schema;
            client.log(&format!("{} — {}", schema.operation, schema.description));
            match section.fields() {
                Ok(fields) => for (name, values) in fields {
                    client.log(&format!("{name} = {}", values.join(", ")));
                },
                Err(error) => client.log(&error.to_string()),
            }
        }
        after = view.page.next;
        if after.is_none() {
            return Ok(());
        }
    }
}
```

Use `section.schema.response` for each field's scalar type, array flag
and length. Keep 64-bit values as decimal strings until parsing them
into the declared integer type.

The selection links the local player to the controlled character. Health
and Transform describe ordinary HP and world coordinates. A failed read
leaves component presence unknown. This covers three client sources and
opted-in publications. It cannot enumerate arbitrary ECS data or hidden mod
state. Operation links describe character support. Check platform, arguments,
conditions and the eventual action result separately. Inspection itself
executes no action or publisher callback.

Read at most two sections per request. Host checks up to 4,096 owners and
export slots combined per pass, twice per page. On a request error the list
is incomplete. On `Changed` discard it and restart from the first page.
On `Stale` discard the target too. Each publication has its own age and
can change between pages. A field error belongs to that row alone.

In a [Wasm task](#run-a-wasm-task-on-world-entry) use
`game.inspect(target, after).await?`. Keep output and work bounded. A summary
and three pages take four requests. Keep the cursor and target together
when splitting a longer search across tasks in the same world.
Use `section.element(field, index)?` to format one value by its zero-based
field and array indices. Use index zero for a scalar. Materializing every
element with `fields()` can exceed a guest's fuel allowance on large arrays.

## Use input from Wasm at startup

Run `gatekit init` in an empty directory and install the pinned toolchain's
`wasm32-unknown-unknown` target. Keep the generated `cdylib`. In
`gatekit.toml` set `package.entry` to `"Author_MyPlugin.wasm"`. In
`Cargo.toml` change the SDK dependency to
`gatekit-sdk = { path = ".gatekit/sdk/rust", features = ["guest"] }`.
Replace `lib.rs` with the example below. It presses Space once on the
stock **Press any key** screen and checks that Main Menu appears.

```rust
use gatekit_sdk::inapi::{Error, Key, KeyboardPage, guest::{SessionGame, emit}};

gatekit_sdk::session_task!(run);

async fn run(game: SessionGame) -> Result<(), String> {
    let input = game.input();
    let watch = input.watch().await?;
    let mut press = None;
    loop {
        let state = match input.next(watch).await {
            Ok(state) => state,
            Err(Error::Busy | Error::Unavailable | Error::Ambiguous) => continue,
            Err(error) => return Err(error.into()),
        };
        match (press, state.recipient()?) {
            (None, KeyboardPage::Widget) if state.world == 0 => continue,
            (None, KeyboardPage::SplashScreen) => {
                // The stock fade can eat an input edge on a visible splash.
                loop {
                    let fade = game.ui().find("ScreenFade", "BlockingInput", "").await?;
                    let binding = fade.unique()?.ok_or("Missing fade binding")?;
                    if binding.visible == Some(false) && binding.enabled == Some(false) {
                        break;
                    }
                }
                if input.keyboard().await? != state {
                    return Err("Splash changed".into());
                }
                press = Some(input.tap(state, Key::Space).await?);
            }
            (None, _) => return Err("Expected the splash screen".into()),
            (Some(ticket), KeyboardPage::MainMenu) => {
                let menu = input.keyboard().await?;
                if menu.session != state.session || menu.recipient()? != KeyboardPage::MainMenu {
                    return Err("Menu changed".into());
                }
                emit(format!("Main Menu observed, Space {:?}", input.status(ticket).await));
                input.stop(watch).await?;
                return Ok(());
            }
            _ => {}
        }
    }
}
```

Run `gatekit package`, install the GKM from `dist/` and enable it in a
modded profile. Start offline in keyboard mode with the splash screen
enabled and first-run prompts already handled. The task ignores other
startup widgets, including the license screen. Leave the keyboard idle.
Check the mod's `plugin.log` for **Main Menu observed** and the delivery
status. The example checks the stock fade binding before pressing Space.
Recheck that condition if a mod replaces the screen. An input edge can
precede a screen change. The example awaits
watch notifications through transient gaps in recipient availability.
If the page never changes, the task can remain suspended until shutdown.
Never repeat a press with an uncertain outcome.

`session_task!` runs once at startup, including before a world exists.
Use `game.input()` for the keyboard, mouse and controller. Await each
operation, including `watch_mouse`, `next_mouse`, `send_mouse` and
`stop_mouse`, or the corresponding pad methods. Use `game.ui()` for
visual queries and, in a world, focus and text box input. UI activation
and its tickets require a world task. Neither task needs `--develop`.

The session task can continue across world changes. Discard old watches,
tickets and observations on a transition and start from a fresh watch.
On `Changed` stop the reader and subscribe again. A retired reader can
return `Stale`. Each task owns its own input, even in a package exporting
both entry points. Ending a task, a trap or package replacement releases
its readers, withdraws pending input and releases holds and devices.
Keep the task alive to check the effect. Reloading the package never
replays its session task.

## Run a Wasm task on world entry

Use the [same Wasm project settings](#use-input-from-wasm-at-startup).
Replace `lib.rs` with this reader for the controlled character.

```rust
use gatekit_sdk::inapi::guest::{WorldGame, emit};

gatekit_sdk::world_task!(observe);

async fn observe(game: WorldGame) -> Result<(), String> {
    let hero = game.party().controlled().await?;
    let mut watch = hero.watch_health().await?;
    emit(format!("{} {:?}", hero.uuid(), watch.initial().event));
    emit(format!("{:?}", watch.next().await?.event));
    Ok(())
}
```

Run `gatekit package`, install the GKM from `dist/` in Manager and enable it
in a modded profile. Load a save offline with one local player. Check the
mod's `plugin.log` for the character UUID and initial ordinary HP. After an HP change,
the task logs the next observation and ends. The player needs no compiler,
Tools or `--develop`. To try the same reader in Console, paste the four
lines from `let hero` through the second `emit` into a Script task.
Both use the same [typed game methods](rust/inapi/guest.rs).

Each world gets a fresh task. Await one InAPI operation at a time.
Host allows 16 immediate requests before the next suspension. Keep
`emit` output within 2,048 UTF-8 bytes per guest invocation.
Starting a new health or reaction subscription replaces this task's
previous reader. Waiting for an update suspends the task until delivery.
Use `watch.unsubscribe().await?` to release the reader early.
Task exit, world exit or package replacement releases the reader and
detaches any action wait. Reloading the package does not replay the
task in the same world. Discard selections and keys with their world.
An action already sent can still take effect. Never repeat it under a
new key to recover a lost reply.

The [Open](#from-a-console-task) and [reaction](#rust-task) calls also
work inside a world task. Require an explicit player choice before
automating an answer. Synchronous Transform callbacks cannot suspend.

## Wait for ordinary HP

The [Health Watch example](examples/health-watch/lib.rs) polls each task
once on submission and resumes it on a native wake. In Console use
`run ["gatekit/health-watch"]`, then [run a selector](#run-a-native-example-by-selector).

| Start | Stop | Reader |
| --- | --- | --- |
| 1 | 4 | Ordinary HP of the controlled character |
| 2 | 5 | Independent HP reader for the character controlled when 2 runs |
| 3 | 6 | [Ask Opportunity Attack](#follow-a-question-across-callbacks) |
| 7 | 8 | [Characters around a moving centre](#watch-characters-around-a-moving-centre) |

Use 9 to write the buffered trace to the package log and clear it.
The trace holds up to 8,000 bytes and reports overflow. Buffering avoids
delaying the next reader with a disk write during Wake.

```rust
async fn once(client: gatekit_sdk::Client) -> Result<(), gatekit_sdk::inapi::Error> {
    let hero = client.game().party().controlled()?;
    let mut watch = hero.watch_health()?;
    client.log(&format!("{:?}", watch.initial()));
    let update = watch.next().await?;
    client.log(&format!("{:?}", update.event.current()));
    watch.unsubscribe()?;
    Ok(())
}
```

First poll inside the mod's native callback in the active world. Keep the
task alive after Pending and release it on world leave or shutdown. Avoid
blocking the game thread. Dropping a pending future cancels its wait without
advancing the cursor. Dropping the reader requests unsubscription.
For ordinary synchronous access use `hero.health()?` or read one buffered
update with `watch.try_next()?`. For reaction subscriptions use
`stream.next().await?` or `stream.next_event()?`.

Each reader binds the session, world, UUID and full client handle.
The [health events](rust/inapi/health.rs) compare current and maximum HP
only. Writes can merge or cancel before publication. Verify cause and
actor separately. On `Gap`, replace the baseline or mark it unknown until
recovery. Absence without error ends the stream. Discard stale readers.

Host retains 64 changes per target with at most 32 targets, 128 health
readers and 256 pending waits across native and Wasm streams. Readers of one
character share observations. Cancelling the last reader frees its history.

## Switch characters and cross a trigger

Build the [Party and World example](examples/party-world/lib.rs) in a
developer profile. Use a disposable save, one local player offline and
the reference Steam build. Start in free exploration after world entry, outside
dialogue and combat. [Run one selector at a time](#run-a-native-example-by-selector)
on `gatekit/party-world`. The two readers are independent.

| Selector | [Example](examples/party-world/flow.rs) operation |
| --- | --- |
| 1 | Subscribe to local control. Read the baseline roster in order, up to four members. |
| 2 | Request a fresh party sample. |
| 3–6 | Select the first through fourth member of the **initial** roster by identity. Choose a different, available companion. |
| 8 | Return to the character controlled at registration. |
| 7 | Stop the party reader. |
| 11 or 15 | Subscribe to the movement tutorial trigger. Choose the inside destination with 11 or the outside destination with 15. |
| 12 | Request fresh server position and membership for the same character. |
| 13 | Request movement to the destination chosen at registration. |
| 14 | Stop the trigger reader. |
| 9 or 16 | Check duplicate rejection for the last admitted selection or walk respectively. Expect `Invalid`. |

**Party.** Start with 1 and wait for the baseline, then use 2. If the
second entry is a selectable companion, use 4. Wait for a passive change
to that character, use 2 and compare the player ID, UUID and instance with
the separate client selection. Use 8 and verify the return the same way.
Finish with 7. A party member can be unavailable for control.

**Trigger.** Use the starting room on the Nautiloid near
`[49.877068, 17.213867, -425.50018]` in world metres. Check that the
short path is open. Use 11, then 12. Verify `inside=0` for
`MovementTutorialArea_001` (`b0b8d325-fcbd-4a46-aa1d-181e44d47766`).
Use 13 once to walk toward `[53.561577, 18.058441, -426.28915]`.
Look for a passive transition to `inside=1`. Check the original character
and trigger, then use 12 to compare a new position with the client read.
The crossing can precede arrival. Stop with 14. For the reverse trip,
start with 15 and expect the opposite transition. A crossing can affect
Story and the movement tutorial. BG3 can teleport a character if a path
becomes blocked. A membership change alone cannot establish how it moved.

The [native SDK](rust/inapi/party_world.rs) exposes these readers as
`game.watch_party(*hero)?` and `game.watch_zone(key)?`. Await
`watch.next().await?` for the baseline and subsequent records. Use
increasing positive request numbers for `sample(n)`, `select(n, target)`
and `walk(n)`. A numbered action record describes the state before
dispatch. Passive records have request zero after the baseline. Verify
control or position independently through `game.party().controlled()?`
or `hero.position()?`. Client replication can lag behind the server.
During a switch the client can return `Ambiguous` even after the server
reported the new selection. Keep the server observation and confirm the
client independently before acting again. Each reader has one slot per
session. A roster change requires a new party reader. The trigger reader
supports volumes containing their own reference point and a walk to the
opposite side on a safe surface. A passive position update can mark
arrival without changing membership. Compare successive `inside` values.
On an observation error the example drops that reader. Obtain a fresh
baseline after a gap, change of world or loss of control over a watched
walker. Never replay an uncertain action. Unsubscribing cannot reverse
an action already sent to the game.

## Nearby characters and containers

Use the [native InAPI example](rust/inapi.rs) under **Read a character**.
It projects one search around the hero into `nearby.containers()` and
`nearby.characters()`, then pairs each character with its `snapshots()`
result. Nearby characters can include NPCs. For a [Story flag](#observe-and-change-a-story-flag)
select the local player's character with `party().controlled()`.

The centre can also be an explicit `[x, y, z]` point in metres on the
current level. Y measures height. The sphere includes its boundary and
can include the querying character. Distance tells you nothing about
visibility, interaction, party membership or routes. The search covers
published client entities with a position on the current level. It excludes
entities marked `OffStage` and inventory members. A world container is an
item with its own inventory.
Use `nearby.rows` for the original positions and kinds. Search order is
unspecified. A zero UUID denotes an absent stable UUID.

Both projections reuse the original observation. The batch makes one
fresh Host call and returns one result per input in order. Use
`game.snapshots(&characters[..2])` when at least two were found and you
only need the first two, or `game.snapshot(characters[0])` for one.
Reads are non-atomic. A character's two samples can disagree during
movement (`Changed`). A missing component or UUID yields `Unavailable`.
A stale identity or a reload yields `Stale` for the affected target.
Keep each failure with its target. If the world changes during sampling,
the whole observation can fail. More than 512 matches or requested targets
yields `Capacity` without a partial list.

In the developer console, use `inapi.world.nearby [{"x":1,"y":2,"z":3},15]`
with a point on the loaded level. For `inapi.character.snapshots`, enclose
the entire search result in a one-element argument array. You can also
pass its `characters` array as that element. See `inapi.help ["character.snapshots"]`
for an example with an explicit target. Preserve the decimal string
`instance` when transferring JSON.

## Follow status applications and removals

Follow the [native reader example](rust/inapi/status_change.rs) for
`Game::watch_status_change` after entering an offline world. Register
before the interaction and retain the original target. The first
`event = watch.next().await?.state` is a matching notification.

`event.applied` is 1 for [StatusApplied](https://docs.baldursgate3.game/index.php?title=StatusApplied)
and 0 for [StatusRemoved](https://docs.baldursgate3.game/index.php?title=StatusRemoved).
`event.name()` returns the exact Stats identifier (1–127 visible ASCII bytes).
`event.cause` is the UUID reported by Story in canonical byte order.
Expiry can report an all-zero cause. The signed `event.action_id` refers to
the original application and can be −1. Neither field proves ownership
of a particular status instance. Check current state and gameplay effects
separately.

Use `try_next()?` to consume an already buffered event. Repeated identical
notifications have distinct cursor positions. The journal retains 64
events. On a gap (`Changed`), a lost source or a retired world (`Stale`),
discard the old cursor and recheck the character before subscribing again.

Use [`game.status_request`](rust/inapi/status_request.rs) in an offline
single-player game on the reference Steam build (Vulkan or DX11). The server accepts
one outstanding request. `StatusRequest::new(action, name, bonus, instance)`
uses `GK_TEMP_` followed by 1–55 uppercase ASCII letters, digits or
underscores. Use zero for unused fields.

| Action | Arguments | Result |
| --- | --- | --- |
| 0 | Name | Read the registered bonus, current Intelligence and active server status entities. Zero bonus means no matching runtime registration. |
| 1 | Name and a bonus from 1 through 4 | Create a new BOOST with its own stack ID. Read back the actual bonus. A second definition conflicts. |
| 2 | Registered name | Apply for 120 game seconds when Intelligence plus the bonus is at most 20. |
| 3 | Registered name and exact instance | Remove the one matching instance created by this package on this character. |

The last two replies contain the **pre-command** sample. Check the
notification and read again. An independent application can have the same
name and cause. The server binds the full entity identifier during the
matching Story event. A subsequent read cannot grant ownership.

After a world change, finish polling or drop the original future to release
its ticket. A completed reply describes the original world. An interrupted
read or a request retired before dispatch returns `Stale`. If a write may
have started and its result is missing, expect `OutcomeUnknown`. Host keeps
up to 128 retired replies and refuses new requests with `Capacity` while
all slots are occupied.

One definition occupies its slot for the life of the game process.
Only the creating package revision, original world and controlled character
can mutate it. After a load in the same process a definition can still
be readable. Start a fresh process to create another. The effect uses a
hidden status, so check Intelligence instead of relying on a portrait icon.

The save adapter excludes the bound instance at the server's status
serializer. This covers a settled effect on the registered character.
Avoid saving during a pending change. External applications and unrelated
writers are outside this guarantee. On `OutcomeUnknown`, keep the original
save, inspect current state and avoid replaying the command. Do not rely
on loading alone to check persistence. A missing prototype can hide a
serialized status on reload.

### Runtime Status example

From the SDK root, run
`gatekit --project sdk/examples/runtime-status/gatekit.toml package`.
Install and enable the GKM from the example's `dist` directory in a
disposable profile. Launch with `--develop`. In free exploration outside
combat and dialogue, keep control of one character with Intelligence
at most 18. Avoid saving while a change is pending.

In Tools send
`{"op":"call","name":"run","args":["gatekit/runtime-status"]}` to discover
the [native package](examples/runtime-status/lib.rs).
[Run one selector at a time](#run-a-native-example-by-selector). Check new entries in
`GateKit/Player/Mods/gatekit/runtime-status/plugin.log` in the profile's
game workspace. Wait for each server request's `reply` before sending
another. The listener wakes independently.

| Selector | [Operation](examples/runtime-status/flow.rs) |
| --- | --- |
| 1, 8 | Start or stop listening for applications and removals. |
| 2 | Request Intelligence, the bonus for `GK_TEMP_INSIGHT` and up to 32 active instances. A larger list fails with `Capacity`. |
| 3, 9 | Request creation with +2 or +3 Intelligence under the same name. Use 9 after 3 to test conflict handling. |
| 4, 6 | Request application to the selected character or test rejection with a stale character instance. |
| 5, 7 | Request removal by the last instance read with 2 or test rejection with an incorrect status instance. |

For a round trip, start with a fresh game process.

1. Run **2**. Record Intelligence and verify zero bonus and no matching
   instance. Run **1** and wait for `subscribed`.
2. Run **3**, then **2**. Expect bonus 2 and unchanged Intelligence.
3. Run **4** once. Check for `passive` with `name=GK_TEMP_INSIGHT` and
   `applied=1`. Run **2** to verify a single instance on the same actor
   and Intelligence two points above the original score.
4. Before expiry run **5** once. Check for removal of that status with
   `applied=0`. Run **2** to verify the instance is gone and Intelligence
   has returned to its original value. The definition still reports
   bonus 2. Run **8** and check for `unsubscribed`.

Mutations are Cheats and require an available runtime provider. An
`Unavailable` reply cannot establish the effect. Use 2 before and after
each change. Compare Intelligence and the individual instance and cause
with the separate `passive` entries. Only a single matching self-sourced
instance with a reported bonus can be selected for removal. The provider
must still check ownership. Never repeat a request with an unknown outcome.
The log reports elapsed microseconds from submission to reply, including
delivery. Listener timestamps share the same clock.

## Observe and change a Story flag

Use an isolated save in the Nautiloid's Nursery before investigating
the brine pool. Start a [native future](examples/health-watch/lib.rs)
from a key or research callback after world entry. Keep the same controlled
character. This [Story API](rust/inapi/story_flag.rs) supports one reader
and one object flag, `TUT_Start_State_InvestigatedPool`, in an offline
single-player game on the reference Steam build.

Keep the watch between callbacks. Await each result or use `try_next()`
for one buffered observation (`None` means idle). Setting and clearing
the flag are **Cheats**. Run each step once. An unexpected change stops
the example so the player can recheck the character and the flag.

```rust
use gatekit_sdk::inapi::{Error, Game, StoryFlag, StoryFlagWatch};

async fn expect(watch: &mut StoryFlagWatch, request: u64, set: u32) -> Result<(), Error> {
    let state = watch.next().await?.state;
    if (state.request, state.set) != (request, set) { return Err(Error::Changed); }
    Ok(())
}

async fn start(game: Game) -> Result<StoryFlagWatch, Error> {
    let mut watch = game.watch_story_flag(StoryFlag {
        target: game.party().controlled()?.target(),
        uuid: StoryFlag::INVESTIGATED_POOL,
    })?;
    expect(&mut watch, 0, 0).await?;
    watch.sample(1)?;
    expect(&mut watch, 1, 0).await?;
    Ok(watch)
}

async fn change(watch: &mut StoryFlagWatch, set: bool, n: u64) -> Result<(), Error> {
    if set { watch.set(n)?; } else { watch.clear(n)?; }
    expect(watch, n, u32::from(set)).await
}
```

1. Call `let mut watch = start(game).await?;`. Interact with the pool.
   Confirm that the Investigation answer is available, then leave the
   conversation. Avoid touching or attacking the pool.
2. Outside dialogue, call `change(&mut watch, true, 2).await?;`. Reopen
   the conversation with the same character. Check that the Investigation
   answer is absent and the other two answers are present. Leave, then call
   `watch.sample(3)?;` and `expect(&mut watch, 3, 1).await?;`.
3. Call `change(&mut watch, false, 4).await?;`. Reopen the conversation.
   Check that Investigation is available again. Use `watch.sample(5)?;`
   and `expect(&mut watch, 5, 0).await?;` to confirm the clear flag.
4. For a passive change, keep the watch and choose Investigation normally.
   Await `expect(&mut watch, 0, 1).await?;` without issuing another command.
   Call `watch.unsubscribe()?;`. Reload the isolated save to restore
   dialogue history and the roll. Clearing the flag alone cannot undo them.

For an independent [dialogue check](UI.md#follow-a-dialogue-and-request-one-action),
compare the actor and player on the new instance. Wait for the displayed,
enabled answers. Identify Investigation by node
`3f3404b2-43db-42c2-8dea-f75620f3d7dd`. An answer index can be reused.

The server reads the flag on registration, on request and after a matching
Story notification. Changes between observations can merge. Request zero
identifies the baseline or a passive change. A write can produce only its
numbered observation. Admission alone proves no change.

Use increasing, nonzero numbers even after an error. `Busy` means contention
or work in progress. `Unavailable` leaves the value unknown. On a gap,
stale identity or lost reply, stop and check the world, character and flag
again. Never replay an uncertain change.

## Observe a bystander's CombatCower decision

In a native callback, choose one nearby living NPC by UUID and instance.
Use a local single-player world on the reference Steam build. The server checks
that the NPC is on stage, outside the party and combat, with Anubis enabled
and the stock `DefaultCharacter` configuration. One watch can be active at a
time. Changes to the tree or other writers of its flags can invalidate the
interpretation below.

Start the [native future](rust/inapi/cower.rs) from a key or research
callback, following the [wake example](examples/health-watch/lib.rs).
Enroll before a nearby fight begins. An eligible civilian can cower while
remaining outside the turn order. A combatant or a party member cannot
serve as the witness. For a character able to fight, faction relationships
can prevent this choice.

```rust
use gatekit_sdk::{Client, inapi::{Error, Target}};

async fn observe(client: Client, npc: Target) -> Result<(), Error> {
    let mut watch = client.game().watch_cower(npc)?;
    let initial = watch.next().await?;
    client.log(&format!("baseline {:?}", initial.state));
    loop {
        let state = watch.next().await?.state;
        if (state.cowering, state.status, state.no_cower) == (1, 1, 0) {
            break;
        }
    }
    watch.sample(1)?;
    loop {
        let state = watch.next().await?.state;
        if state.request == 1 {
            client.log(&format!("direct read {state:?}"));
            break;
        }
    }
    watch.unsubscribe()
}
```

`cowering` reads the branch's `GLO_State_Cowering` flag. `status` reports
`ANIM_COWER`. Either change can arrive first. Flag and status events wake
a server read, so several transitions can merge in one update. A zero
request identifies the initial snapshot or a passive update. A nonzero
request identifies a fresh sample for that command.

To change the choice, follow the [suppression and release example](rust/inapi/cower.rs).
Use a new, increasing request number for each call. `suppress` sets only
`GLO_State_NoCower` on a currently cowering witness. Wait for both
`cowering` and `status` to clear, then confirm with `sample`. Call
`restore` and verify that `no_cower` clears. If conditions still hold,
observe the new decision and status and read them again. The NPC can
also leave this branch when combat ends.

Keep an explicit way to release the change before saving or leaving the
world. Closing cancels queued work and requests cleanup of a confirmed
override. It cannot confirm that cleanup ran. Never replay an uncertain
write. After a gap or replacement, check the NPC and its flags before
starting a new watch. The watch does not restore a previous sitting pose.

## Watch characters around a moving centre

Start [Health Watch](#wait-for-ordinary-hp) with selector 7. Flush the
trace with 9 and look for reader 4. Stop it with 8. The 15 metre sphere
follows the character controlled at registration, even after a switch.

The [World::around example](rust/inapi/spatial.rs) uses the character filter and
inclusive 3D distance of `nearby`. The initial snapshot and its cursor
describe the same publication. Track the full instance in that session
and world, including when a UUID is absent. Positions describe the sampled
rows. Within-set movement and row order do not produce events.

Apply the three lists in `Changed` together. Remove `left` and `removed`
using their prior instances, then add `entered`. Only `removed` confirms
destruction. A character can cross and return between publications without
an observable change. A `Gap` discards prior membership. Use the returned
snapshot, or treat membership as unknown until recovery if it contains an
error. Both `CenterLost` and `WorldEnded` stop the reader. Follow the same
[waiting and cancellation rules](#wait-for-ordinary-hp) as for HP.

Up to eight distinct centre and radius pairs share 128 spatial readers.
Each pair retains 64 publications and supports up to 128 members.
The client grid supplies up to 4,096 cells and 4,096 candidates per
observation. An oversized query returns `Capacity` without a partial set.
The read budget can also run out before these limits. Cancel finished
readers too. When all reader slots are taken a new registration can
reclaim a finished stream, making its remaining cursors stale.

## Open a world container

### From a Console task

Open **Script** with Tools connected and choose the example from
`inapi.help ["character.open_with"]`. The returned `script` is a complete
Rust task for a world container on the Nautiloid. Use one local player
offline, leave dialogue and make sure the normal keyboard HUD is visible.
The script searches a 30 metre sphere around the controlled character.
For another target, replace the 32 hexadecimal digits in `selected`
with the UUID in canonical order. Use underscores for hyphens. The search
must yield exactly one matching container. The game can still refuse it.

**Preview** checks the types. **Run** starts a new task. Run it once,
then inspect `tasks` even if Tools disconnect. The example emits both
identities and a reserved key before submitting. It prints the ticket
on acceptance, then waits for the outcome with
`game.open_wait(ticket).await?`. An early answer is retained.
For a fresh intention that needs no recovery key, the shorter call
`let ticket = hero.open(chest).await?;` is also available.

A task can finish with a refused or uncertain action. Check
`result.state_name()`. **Confirmed** requires a matching positive answer,
the world opening and a visible contents window for that player and
container. Closing the window later preserves this evidence. Read
`game.open_status(ticket).await?` to request fresh observations after
completion. Check for newer world and UI sample times before using
`world_now` and `ui_now`. To recover a lost ticket in the same session
and world, repeat only the original `hero.open_with(chest, key)` call
with the exact same selection and key. Cancelling or replacing the task
releases its wait. The accepted action can still run. Use
`game.open_cancel(ticket).await?` for an explicit cancellation request.
After dispatch neither cancellation undoes the action.

### From a native callback

Each `hero.open(chest)?` requests a new [Fair action](rust/inapi/open.rs).
Select one placed container by identity and use the controlled character.
The character can approach and the game can apply costs and consequences.
To open the same container again, first verify closure in both the world
and the player's UI.

For repeatable delivery, reserve `let key = game.open_key()?;` before the
first call to `hero.open_with(chest, key)`. Keep all three values. After
a lost response, use the same call to recover the original ticket.
Changing a bound choice returns `Conflict`. Evicted keys return `Stale`.
Discard tickets and keys when the world or Host session ends. See
`inapi.help ["character.open_with"]` for the Console command.

Read `game.open_status(ticket)?` on a later callback. Check the observed
effects separately from the current world and UI samples.
`game.open_cancel(ticket)?` ends the wait and cannot undo a dispatched
action. Late evidence can still arrive. Never use a new key or a plain
open to resolve a missing reply or `UnknownCompletion`.

## Compare a reaction with the player's view

With one local player offline, equip a main-hand weapon and enable
**Ask** for Opportunity Attack. When an enemy leaves reach, compare the
reaction popup with the [full combat offer](#answer-an-opportunity-attack).
This native query leaves the question open.

```rust
use gatekit_sdk::{Client, inapi::Error};

fn compare(client: Client) -> Result<(), Error> {
    let game = client.game();
    let player = game.party().controlled()?.player;
    let view = game.view(player)?;
    let offers = game.combat().reactions()?;
    if view.question == 0 {
        client.log("No reaction controls shown");
    } else if let Some(offer) = offers.iter().find(|offer| view.matches(offer)) {
        client.log(&format!("Shown: accept={} decline={}. Full offer price: {:?}",
            view.accept, view.decline, offer.reaction_cost()));
    } else {
        client.log("No matching offer across the two reads");
    }
    Ok(())
}
```

In a Console or Wasm task use `game.view(player).await?`. See
`inapi.help ["view"]` for the complete task. Both reads start the same
observer on demand. Host checks the server question and then the controls
in the local player's UI. A read returns the latest published observation
and can fail with `Unavailable` before the first publication, for another
player, or when Host cannot verify the source. Treat an error as unknown.
Each view request asks for one UI update. A later read can return the
previous publication while the new one is pending. A full combat observer
continues to monitor an open question. Only the single-player keyboard
popup with verified command bindings is supported. Noesis visibility
includes hidden ancestors but cannot rule out clipping or occlusion.

[PlayerView](rust/inapi/view.rs) identifies the world, session and player.
When neither control is shown the question, option and reactor UUID are
zero. Decline alone identifies the question and reactor. Only a visible
attack supplies a nonzero option. `matches` compares these identities
across independent reads, which may straddle an update. Visibility describes
the UI controls. It cannot confirm rendered pixels or permission to answer.
Full reads remain available independently of this query.

## Watch a main-hand attack

Use a native Rust package with one player offline on the reference Steam build.
Choose the controlled character on their turn and pass the current
[`Target`](rust/inapi/attack.rs) of a visible enemy in the same combat.
Use the equipped main weapon with a direct attack, within 1.5 m for melee
or 15 m for ranged. The adapter checks a conservative range, the weapon
grant and Action Points. BG3 still decides whether to execute the attack.

Start with the [Game::watch_attack example](rust/inapi/attack.rs). It submits
a single ordinary attack after the server baseline, checks the launch and
result, then verifies that one Action Point was spent. Wait for each
numbered update before sending another command. Use increasing, nonzero
request numbers. Read buffered updates with `try_next()` or await `next()`.

Passive records have `request == 0`. The launch (`outcome == 1`) comes from
UsingSpellOnTarget. The result joins AttackedBy on both actors and the
same Story action ID. A miss (2) requires MissedBy and zero damage. Positive
damage (3) can differ from HP lost. Zero damage without a confirmed miss (4)
is inconclusive. Compare `hp` and `actions` to the baseline. Samples are
taken at a Story drain, so the launch update may already reflect the cost.

Call `sample` at the result cursor to read fresh HP and actions alongside
the recorded proposal and decision for that action ID. This numbered read
has outcome 0. BG3 supplies the original only during the roll. The supported
range is `AttackWatch::THRESHOLDS`. A later attack can have a different input.

To test a **Cheat**, call `watch.install(n, threshold)` before attacking
and check the returned
`threshold`. On the result, compare [the roll](rust/inapi/attack_roll.rs)
with the independent `critical_hit` flag from CriticalHitBy. A zero
`roll.original` means no matched roll was observed. A zero `roll.natural`
means the result is unknown. BG3 can omit the returned threshold
(`roll.threshold == 0`) even when the die and classification are known.
Check `roll.restored` for release of the adapter. Call `watch.remove(n)`
and wait for the numbered update with threshold zero. Repeat on a funded
turn and compare the original and applied thresholds.

Only one attack watch can run at a time. Keep it alive between callbacks.
The watch can receive attacks without a command. If observations overlap,
the source changes, or a result never arrives, treat the outcome as unknown.
Cancel the watch and avoid resubmitting an uncertain action.

## Answer an Opportunity Attack

With one local player offline, enable **Ask** for Opportunity Attack.
When an enemy leaves reach, inspect the [combat offers](rust/inapi/reaction.rs).
An empty list means no current manual offer. Automatic use and disabled
reactions create no choice. `Unavailable` means Host cannot verify the
source. A compound or ambiguous question cannot be answered here.

Use an armed character. Inspect the Interrupt with `offer.definition_name()`
and its applicable action with `offer.action_name()`. The action can be
unknown. `offer.reaction_cost()` returns the current price in Reaction
Points. `Some(0)` means free. For `None`, check `offer.cost_state_name()`
for `Unknown` or `UnsupportedResource`. The character's current balance
is `offer.points`. Game availability (`offer.available`) and InAPI's ability
to submit each answer are separate. Check `answer_reason_name` for
`accept_reason` or `decline_reason`. A missing price can still permit
decline. Host checks the live option again before sending the answer.

### Rust task

The `script` in `inapi.help ["combat.accept"]` or
`inapi.help ["combat.decline"]` handles one question for the character
controlled at launch. Preview the script before running it. Each Run
can answer the current or next question. Both examples require a known
action and an affordable price of at most one Reaction Point.

Use `let mut stream = game.combat().subscribe().await?;` to start
observation and await a verified snapshot and cursor. No earlier read or
other observer is required. The snapshot can already include a question.
Check `stream.initial()` first. Await `stream.next()` for
subsequent changes. Get the latest choice from `stream.current()?` and
recheck it after every change. Preserve it with the key from
`game.combat().key().await?` and the intended answer before calling
`offer.accept_with(key).await?` or `offer.decline_with(key).await?`.
Only repeat that exact delivery for recovery. From a later task call
`game.combat().answer(saved, key).await?` with the original
`ReactionRequest { world, session, question, option, decision }` and
key. The decision is `ACCEPT` or `DECLINE`. An unused key can still
submit an answer, so never replace a lost key or infer a missing field.

Use `game.combat().wait(ticket).await?` to receive the terminal record
even when it arrived before registration. Check `result.state` against
`REACTION_CONFIRMED`. An `Ended` event only establishes that the question
closed. Unsubscribing or stopping the task leaves the ticket intact.
Use `game.combat().status(ticket).await?` to inspect it later. A call to
`game.combat().cancel(ticket).await?` cannot undo a dispatched answer.

### Native callback

This example takes the server event UUID and option ID selected by the
caller. Check the player, reactor, provoker, availability, cost and balance
when making that selection. The current portrait does not select an offer.

```rust
use gatekit_sdk::{Client, inapi::{ANSWER_ALLOWED, Error, ReactionTicket}};

fn answer(client: Client, event: [u8; 16], option: u64, accept: bool)
    -> Result<ReactionTicket, Error>
{
    let combat = client.game().combat();
    let offers = combat.reactions()?;
    let [offer] = offers.as_slice() else { return Err(Error::Ambiguous) };
    if offer.event != event || offer.option != option {
        return Err(Error::Stale);
    }
    let reason = if accept { offer.accept_reason } else { offer.decline_reason };
    if reason != ANSWER_ALLOWED { return Err(Error::Unavailable); }
    let key = combat.key()?;
    // For recovery, save (*offer, key, accept) before delivery.
    if accept { offer.accept_with(key) } else { offer.decline_with(key) }
}
```

Both answers are **Fair**. Host rechecks the original question and invokes
the game's normal response. A ticket records acceptance by Host. Read
`client.game().combat().status(ticket)?` on a later callback. `Confirmed` requires
resolution and continued combat. Accept also requires manual use, a matching
attack against the provoker and the expected debit, even on a miss.
`status.actual_action_name()` reports the observed action. Compare
`status.before` and `status.after` only with `status.cost_known == 1`.
Decline preserves the balance. `combat.cancel(ticket)?` stops waiting
without declining.

After a lost reply, repeat the saved offer, key and decision while retained.
Host retains up to 128 unused reservations and 128 tickets.
A changed answer under a bound key gives `Conflict`. A superseded question
with a new key gives `Stale`. Never retry `UnknownCompletion` with a fresh
key. The shortcuts `offer.accept()?` and `offer.decline()?` each reserve
a fresh key. See `inapi.help ["combat.accept"]` in the Console.

## Follow a question across callbacks

Use [Combat::subscribe_ready](rust/inapi/reaction/events.rs) in a native
task to start observation and await the first verified snapshot. Poll
once in a running world callback and resume on wake. A failure to
establish observation returns an error. Drop the future to release a
pending reader. The [Health Watch example](examples/health-watch/lib.rs)
uses selector 3 to run this task and 6 to cancel it.

For an immediate check use `combat.subscribe()?` or the direct Console
command `inapi.combat.subscribe []`. Either can return `Unavailable` during
setup without creating a reader. The [Reaction Stream example](examples/reaction-stream/lib.rs)
uses this immediate form and keeps a successful reader across developer
commands. It observes one armed main-hand Ask option without answering it.

~~~text
cargo test --manifest-path sdk/examples/reaction-stream/Cargo.toml --locked --offline
cargo build --manifest-path sdk/examples/reaction-stream/Cargo.toml --release --locked --offline
gatekit --project sdk/examples/reaction-stream/gatekit.toml package
~~~

In Console use `run ["gatekit/reaction-stream"]`, then
[run one selector at a time](#run-a-native-example-by-selector).

| Selector | SDK call | Log |
| --- | --- | --- |
| 1 | `client.game().combat().subscribe()?` | `Snapshot` with a position and the current question, or a null question when empty |
| 2 | `stream.next_event()?` | One buffered change or `Idle` when caught up |
| 3 | `stream.unsubscribe()?` | `Unsubscribed` for that reader |

Start before or during a question. Each source keeps 64 changes for 128
readers. Drain on later callbacks without spinning. The queue never samples
the game. An open offer appears in the initial snapshot. `Appeared` and
`Changed` carry the option at that position. `stream.current()?` binds it
to this client. `Ended` retains the old offer but gives no cause. Check
the answer ticket separately.

Replace the snapshot on `Gap`. Empty means no observed question. An error
means unknown until recovery. Unsubscribe on `WORLD_LEAVE` and `SHUTDOWN`
and subscribe anew after reload. Drop requests cancellation without
confirmation. Copied events and submitted actions remain intact.

## Storage examples

[Storage Counts](examples/storage-counts/README.md) compares all three
scopes using a single counter schema. Follow its two branches and second
campaign to check which values travel with one LSV.

[Play Clock](examples/play-clock/lib.rs) measures real time including pauses.
It reads once on world entry, computes totals from that start time and logs
only matching successful saves. It preserves unknown or unavailable data.
From the extracted SDK run

```text
cargo test --manifest-path sdk/examples/play-clock/Cargo.toml --locked --offline
cargo build --manifest-path sdk/examples/play-clock/Cargo.toml --release --locked --offline
gatekit --project sdk/examples/play-clock/gatekit.toml package
```

Install the GKM in an isolated profile. Load a verified save, make two new
saves and reload the first. Check the package log for that branch's clock.
Totals use eight little-endian bytes for milliseconds. Empty means zero.

**Check capabilities before subscribing.** SDL supplies CAN_INPUT and
CAN_LOCALIZE. On verified Steam DX11 and Vulkan images, CAN_WORLD delivers
events on the SDL event thread when client and local server agree.
Neither a missing server nor user count identifies a network guest.
Two local players can share world and save authority.

World generations are session-local and independent of equipment IDs.
Keep frame and equipment choices temporary until verified WORLD_ENTER
establishes a Save context. Apply the confirmed campaign's preferences.
Clear the generation on WORLD_LEAVE. Never write a fallback file beside
an LSV when storage is temporarily unavailable.

| Capability | Event or service | Contract |
| --- | --- | --- |
| CAN_WORLD | WORLD_ENTER | A new generation for every load, including a reload of the same slot. Value 1 means local or host and 2 means guest. Replace all previous actor preferences. |
| CAN_WORLD | WORLD_LEAVE | Discard stale UI commands and pending edits. The old storage context is already unavailable. |
| CAN_WORLD and CAN_RESEARCH | RESEARCH | Developer-only native callback addressed to this package in a running local world. The generation identifies the Host world. The value is a package-defined positive `u32` selector from the developer console's `run` command. Reject unknown selectors. |
| CAN_WORLD and CAN_SAVE | BEFORE_SAVE | Value is the transaction ID. Write only from this callback with the event's generation. Record your revision only if the write succeeds. Omitting a write retains the previous section. Pass None to delete a record. Empty bytes are a value. |
| CAN_WORLD and CAN_SAVE | AFTER_SAVE | Value is the matching transaction ID after successful engine confirmation or zero after failure or cancellation. Clear a pending edit only if the acknowledged revision is still current. |

Use the [Rust storage client](rust/storage.rs) with the selected scope.

- `Scope::Profile` is available at initialization when the local file is readable.
- `Scope::Campaign(generation)` follows the verified GameSessionID in this profile across branches. Read CAMPAIGN with an empty name and index zero for the confirmed identity.
- `Scope::Save(generation)` follows the exact LSV. Read it on WORLD_ENTER and stage changes from BEFORE_SAVE. A guest cannot claim a local host's world.

A schema identifies a key, schema ID, lowercase SHA-256 of the declaration, encoding and public visibility. Internal records are readable but may change. Use `record_at` to enumerate and `record` to read another owner's metadata and bytes. Use `load` with your own schema. Only `Ok(None)` means absent. Preserve unknown or unreadable data. Each record accepts up to 256 KiB.

Use `store` to change your own records. For another mod's state, call its exported operations. A Save write returns zero when staged. A personal write returns a positive ticket. Check `publication` on demand for the worker result. Never wait on a game or presentation thread. A pending ticket, expired receipt or unavailable result cannot establish successful publication.

Host-role packages require a confirmed game host.
