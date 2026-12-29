# Rust in the developer console

[Developer sessions](DEVELOPER.md) · [Connect](DEVELOPER.md#connect-to-the-game) · [Live help](DEVELOPER.md#inapi-catalog)

## Rust submissions in Tools

Use the pinned Rust toolchain with the `wasm32-unknown-unknown` target.
Tools resolves the guest libraries in `cells` beside `gatekit-dev.exe`.
The compiler runs outside the game. Submit only trusted local Rust.
An ordinary cell reads copied observations and has no game imports.
For live InAPI access or work that survives disconnecting, use a
[Host-owned Rust task](#host-owned-rust-tasks).

~~~jsonl
{"op":"rust","source":"let mut draws = 0_u64;"}
{"op":"rust","source":":on Drawn { draws += 1; (draws, sequence) }"}
{"op":"rust","source":"draws"}
{"op":"rust","source":":off Drawn"}
~~~

In a live session, matching events arrive automatically, sometimes in
batches. Look for `event` set to `rust` for handler output or a gap.
[Offline replay](DEVELOPER.md#offline-replay) delivers pending events
before the next Rust submission.

Check `gap`, `lost`, `through` and `deliveries` before interpreting a
count. Tools fills missing parts of the interval from retained history.
A gap means coverage remains incomplete. Newer events go to the next
delivery. The expression's `obs` keeps its original snapshot.

Use `obs` to inspect results, `:vars` for owned values and `:handlers`
for subscriptions. A world change retires handlers. A failed handler
reports its error and retires. A rejected submission preserves committed
values. Check the inner `error` or `value` as well as the transport reply.
See the [Rust cell compiler](../workbench/src/bin/gatekit-dev/cells/README.md)
for setup and limits.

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
`save` accepts up to 8 KiB and checks the SHA-256 revision read by the
editor. New files require an unused name. Files above 8 KiB and up to
16 KiB open by reference.
Use Ctrl+P on a reference to preview the complete file. An editable
script previews the current draft, including unsaved changes. To select
a saved revision explicitly, use `preview-file kit/events.rs SHA256` or
`run-file kit/events.rs SHA256`. A changed file must be opened again.
A script only runs on explicit request.

The live JSON interface accepts `preview`, `scripts`, `open`, `save`,
`preview-file` and `run-file` as operations. Send command arguments in `source`.
For example, `{"op":"save","source":"kit/events.rs -\nobs"}` creates
a file. Supply its returned revision in place of `-` for an update.

### Host-owned Rust tasks

[Connect Tools](DEVELOPER.md#connect-to-the-game) and keep stdin open
while submitting from Console. In the **Rust** tab (Script), use
`:task` on the first line and write the body of a Rust async function
below it. **Preview** compiles the draft without sending code to Host.
**Run** asks Host to start a new independent instance, even if the same
source is already running. The ordinary `open`, `save`, `preview-file`
and `run-file` commands work with the same header and revision checks.
Compilation needs the pinned toolchain and Tools. After disconnecting,
running tasks continue in Host. Console still accepts `tasks`,
`cancel-task` and direct `inapi.*` commands. Offline replay cannot start
Host tasks.

#### Read the current character

Enter a world with one local player offline. This example needs no
provider mod. Paste the block and choose **Run** to print ordinary HP.

~~~text
:task
let hero = game.party().controlled().await?;
let hp = hero.health().await?;
emit(format!("{}/{}", hp.current, hp.maximum));
~~~

From `gatekit-dev`, send the same source on one line.

~~~jsonl
{"op":"rust","source":":task\nlet hero = game.party().controlled().await?;\nlet hp = hero.health().await?;\nemit(format!(\"{}/{}\", hp.current, hp.maximum));"}
{"op":"tasks"}
~~~

In a `:task` or `:replace` draft, type part of a method name such as
`hero.hea`. Press **Tab** to complete it or choose **Help** to see the
SDK description and a complete script. Use `tasks` in Console to check
the output or error.

Switching control leaves `hero` on the original character. Call
`game.party().controlled().await?` again for the new one. Use
`hero.position().await?` for position or `hero.snapshot().await?`
for both HP and position. Check `revision` and `age_micros` on any
result. The same [units and errors](OBSERVE.md#read-the-same-character-after-switching-control)
apply to direct commands and Rust.

#### Await a container opening

In **Console**, enter `inapi.help ["character.open_with"]`. In
`gatekit-dev`, use the [same help entry](OBSERVE.md#open-a-placed-container).
Copy its `script` including the `:task` line into **Script** or pass the
string as `source` to `preview` and then `rust`. Choose one way to run it.
Each Run reserves a new key and expresses a new intention.

The [example](../../sdk/WORLD.md#from-a-console-task) chooses the
container with UUID `a0a59732-eb0c-489c-a8cb-488ab858de28` on the
Nautiloid. Start within 30 metres with the container closed and no
dialogue or modal window. Change the UUID for another placed container.
The script checks for a unique match before reserving anything. The
character can walk to the target. Keep the original session, world,
player, actor, container and key from the task output for
[recovery after a lost reply](OBSERVE.md#recover-a-missing-open-ticket).

Check `tasks` for the ticket and result. `game.open_wait(ticket).await?` waits
for the outcome once. `game.open_status(ticket).await?` reads the
current record and requests fresh observations after dispatch and
completion. To inspect the same ticket later, replace both numbers in
this example with the ones reported in this session.

~~~text
:task
let ticket = OpenTicket { world: 1, id: 1 };
let check = game.open_status(ticket).await?;
emit(check.state_name());
emit(format!("world {} at {} us, UI {} at {} us",
    check.world_now, check.world_sample_micros,
    check.ui_now, check.ui_sample_micros));
~~~

Compare each sample time with the previous reading. Only an advanced
time establishes a new observation. Values are `YES` (2), `NO` (1)
or `UNKNOWN` (0). The current window and world can change independently
of the recorded outcome. On `UnknownCompletion`, keep the original
ticket and avoid a new attempt. Stopping a task detaches its wait.
To request cancellation before dispatch use `game.open_cancel(ticket).await?`.
Check `dispatched` because the game can already be acting.

#### Await a reaction

Equip a melee weapon, enable **Ask** for Opportunity Attack and take
control of the intended reactor. Use the same
[conditions and recovery keys](OBSERVE.md#answer-an-opportunity-attack) as for
direct commands. This read-only task reports the initial snapshot and
waits for one change. Start it before the enemy leaves reach or during
the question.

Call `subscribe().await?` once. While Host connects the source, `tasks`
shows `AwaitSnapshot` without a cursor position. You can close Console
and disconnect Tools. Host resumes the task on the first verified
snapshot or an error. `Snapshot(None)` confirms an empty server list.
`Snapshot(Some(offer))` includes the current question. Changes after
that position are available through `next()`. A failed subscription
releases the reader. Cancelling the task also releases a pending reader.

~~~text
:task
let mut stream = game.combat().subscribe().await?;
let first = stream.initial();
let choice = stream.current()?.map(|row| (row.question, row.option));
emit(format!("initial={} {} {choice:?}", first.cursor.position, first.event.name()));
let update = stream.next().await?;
let choice = update.event.offer().map(|offer| offer.map(|row| (row.question, row.option)));
emit(format!("{} {} {choice:?}", update.cursor.position, update.event.name()));
~~~

To answer once, copy the `script` from `inapi.help ["combat.accept"]`
or `inapi.help ["combat.decline"]`. In `gatekit-dev` request that same
field with `{"op":"call","name":"inapi.help","args":["combat.accept"]}`.
Preview checks the source. **Run** authorizes the chosen answer for the
current or next question. Each example checks the initial character,
player, Interrupt, availability, answer permission, known action and
an affordable price of at most one Reaction Point. An incomplete offer
can become usable on `Changed`. A gap ends the example.

The task emits the choice and key before submission. Keep that record
for recovery. `combat.wait(ticket).await?` delivers the outcome even
if the ticket finished early. After `Confirmed` the example reads the
matching `Ended` from the stream separately. A miss can still spend a
point. Read the ticket after a lost event or a stopped task. Stopping
the task detaches its waits and leaves the answer with Host.

If the reply was lost, use this recovery task in the same session and
world. Supply all five original numbers and the original `ACCEPT` or
`DECLINE`. A retained answer returns its existing ticket. An unused key
can still submit the request. Never guess a field or reserve a fresh key.

~~~text
:task
let key = ReactionKey { world: 0, session: 0, id: 0 };
let request = ReactionRequest {
    world: key.world, session: key.session, question: 0, option: 0, decision: ACCEPT,
};
let combat = game.combat();
let ticket = combat.answer(request, key).await?;
emit(format!("{ticket:?}"));
let result = combat.wait(ticket).await?;
emit(result.state_name());
~~~

#### Wait for healing

Run this block on a character who can take damage and heal. Check
`tasks` for the initial HP and `Pending`. You can then close Console
and disconnect Tools. After the character loses ordinary HP and later
regains some, open Console and enter `tasks` again. For separate
publications of 10, 7 and 9 HP, expect `initial=10`, `hp=7 delta=-3`
and `hp=9 delta=+2`. The first increase ends this task.

~~~text
:task
let hero = game.party().controlled().await?;
let mut watch = hero.watch_health().await?;
let mut previous = watch.initial().event.current()?.ok_or("Target lost")?.current;
emit(format!("initial={previous}"));
loop {
    let hp = match watch.next().await?.event {
        HealthEvent::Changed(hp) => hp.current,
        HealthEvent::Gap(_) => return Err("Lost updates, start a new watch".into()),
        HealthEvent::Ended => return Err("Target lost".into()),
        HealthEvent::Snapshot(_) => return Err("Unexpected snapshot".into()),
    };
    let delta = i64::from(hp) - i64::from(previous);
    emit(format!("hp={hp} delta={delta:+}"));
    if delta > 0 { break; }
    previous = hp;
}
~~~

A change to maximum HP alone gives a zero delta. Temporary HP and
selection changes do not wake the task. A loss and gain can merge
before publication. The task stops on a [health watch gap](OBSERVE.md#watch-ordinary-hit-points)
because the previous baseline is invalid.

#### Watch a package operation

For this example, install the [Reputation provider](../../sdk/examples/reputation/README.md#build-and-run)
alone in a fresh modded profile. Enter a world and check
`inapi.party.controlled` and `inapi.help ["gatekit/reputation/written"]`.
Use a controlled character with a zero score. Paste the entire block.

~~~text
:task
let key = start["controlled"].clone();
if key.is_null() { return Err("No controlled character".into()); }
let initial = watch("gatekit/reputation/written", 1, key, "value", 10).await?;
let mut total = initial["state"]["value"].as_i64().ok_or("Missing snapshot")?;
emit(format!("initial={total}"));
for _ in 0..2 {
    let row = next().await?;
    let score = row["state"]["value"].as_i64().ok_or("Missing score")?;
    if score > 0 { total += score; }
}
emit(format!("sum={total}"));
~~~

In the **Console** tab, enter `tasks`. Wait for `Pending` and `initial=0`.
Close the panel and disconnect Tools if desired. Using the
[provider's change command](../../sdk/examples/reputation/README.md#read-request-confirm),
add 12 and then subtract 7. Use a fresh key and current revision for
each change. The score enters the range at 12 and leaves it at 5.
Run `tasks` again to see `Completed` and `sum=17`. The ledger belongs to
this example mod and has no effect on BG3 approval.

#### Replace or stop a task

To replace a **Pending** task, copy its decimal `id` and `generation` from
`tasks`. Change the first line to `:replace ID GENERATION`, edit the
formula and Run again. For example, `total += 2 * score;` gives 34 from
the same starting values. `Preparing` means the first package subscription
is still being checked. Wait for the new generation to reach `Pending` or
`Completed` and the old one to become `Replaced`. The new generation
starts with fresh locals and a new baseline. It does not replay the
previous reader's queue. A compilation error or failed preparation
leaves the old one running. Read back the generation after each edit.
The candidate can submit an action on its first poll, before activation
finishes. A failed replacement does not undo an accepted action. Keep its
key or ticket and check the outcome before considering another request.
Numbers can skip and stale commands are rejected.
If the reply is lost, check `tasks` before submitting again. Stop just
one generation with `cancel-task ID GENERATION`. During replacement,
cancelling the candidate keeps the original, while cancelling the original
also withdraws its pending replacement. Closing Console or Tools
leaves Host tasks active until return, cancellation, failure, replacement
or game exit. Host retains up to eight live tasks, one replacement
candidate and the last eight terminal records. Check `error` on each
row, `gaps` for lost stream history and `evicted` for expired records.
If the full list exceeds the Console transcript limit, the index keeps
every retained ID and generation. Use Inspect to open a row's output or
error, or send `{"op":"tasks"}` through Tools for the complete result.

In `gatekit-dev`, start a task that waits for the next world. Substitute
the actual ID and generation for the sample strings before cancelling.

~~~jsonl
{"op":"preview","source":":task\nlet entry = world().await?; emit(entry);"}
{"op":"rust","source":":task\nlet entry = world().await?; emit(entry);"}
{"op":"tasks"}
{"op":"cancelTask","id":"9007199254740993","generation":"1"}
~~~

Check the Rust reply's `value` or `error`. The reported `compile_us`
includes cache lookup. `transfer_us` includes transmission and the initial
Host reply. In the task record, `load_us` measures Wasmi loading,
`last_us` the most recent run up to suspension or exit, and `polls`
the number of guest invocations. `reads` and `read_ns` include the
startup selection. `registrations` and `register_ns` measure health
registrations. `updates` counts subsequent health deliveries, including
buffered ones. `wakes` and `delivery_ns` cover nonempty health wakeups
from reading the journal through guest execution. They exclude display
and time before Host handles the notification.

To [save and run a revision](#preview-and-scripts), send
`{"op":"save","source":"kit/tasks.rs -\n:task\nemit(start);"}`, then
`{"op":"run-file","source":"kit/tasks.rs SHA256"}` with the returned digest.
The compiler and Script tab accept up to 16 KiB of source.
Host accepts up to 1 MiB of Wasm per candidate. Tasks have no
WASI access and share neither Rust cell bindings nor guest memory.
Each task has up to 4 MiB of linear memory and one million fuel units
per poll. Host also limits immediate requests to 16 between genuine
wakeups. Typed reads, action requests, health registrations and buffered health updates
use this allowance. Wait for a change instead of repeatedly querying.
Keep each poll's output within 2,048 UTF-8 bytes. The retained output
is limited to 2,048 JSON-escaped bytes. Check `dropped_bytes`
for the number of original bytes omitted from the beginning.

#### Task inputs and lifetime

The body returns `Result<(), String>` and ends with an implicit `Ok(())`.
Use `emit` for output. The prelude includes `Value` and `json!`.
The `game` methods return typed values. Use `?` to report an InAPI
error in `tasks` or match it explicitly, for example against
`InApiError::NoWorld`. On world exit discard the old character.
Use `world().await?` to wait for entry and select a character again.

Each task can hold one reader for health, reactions or package events.
A new health or reaction reader replaces the previous reader. Starting
a package subscription releases a health or reaction reader. If a
package subscription is already active, continue it with `next()`.
A world wait releases the subscription. Reading a character leaves it
intact.

For package events and watches, the following helpers use JSON values.
`start["controlled"]` is a snapshot key with UUID bytes and a decimal
instance string, or null when no controlled character is available.
Changing control does not move an existing watch.

| Await | Delivery |
| --- | --- |
| `event(name, generation, key).await?` | `Ready` for an exact key |
| `watch(name, generation, key, field, minimum).await?` | `Snapshot` from the event's linked query |
| `next().await?` | `Fact` with `fact`, or `Entered` and `Left` with `state` as the scalar crosses the inclusive minimum |
| `world().await?` | `WorldEntered` with a new `controlled` key |

Use the event's contract generation from `inapi.help`. Encode 64-bit
fields and thresholds as decimal strings. Only one wait is outstanding
per task. A gap ends reliable delivery. A new snapshot can establish
current state but cannot recover missed changes. On world exit,
the old subscription ends with `WorldLeft`. To continue, handle that
error explicitly and subscribe again using the new world. For example,
this task waits for one fact in each world where control is available.

~~~text
:task
let mut entry = start;
loop {
    let key = entry["controlled"].clone();
    if !key.is_null() {
        let delivery = async {
            event("gatekit/reputation/written", 1, key).await?;
            next().await
        }.await;
        match delivery {
            Ok(row) => emit(&row["fact"]),
            Err(reason) if reason.starts_with("WorldLeft") => emit(reason),
            Err(reason) => return Err(reason),
        }
    }
    entry = world().await?;
}
~~~

### Publish operations from Script

Enter a world, connect `gatekit-dev` and paste the complete
[Reputation source](../../sdk/examples/reputation/console.txt) into Script.
Leave the Reputation package uninstalled. Its consumers can already be
running with optional imports. The header `:provider gatekit/reputation`
names the owner of every export. See the [SDK guide](../../sdk/EXTENSIONS.md#publish-from-console)
for a smaller example.

**Preview** compiles and inspects declarations in Tools. **Run** also
uploads Wasm. Host checks the actual guest catalog and publishes the group
in the current world. In Console enter `inapi.help ["gatekit/reputation"]`.
Rows with `source` equal to `console` include the owning task key.
Use the [live walkthrough](../../sdk/examples/reputation/README.md#read-request-confirm)
to read a score and change it. Disconnecting Tools leaves the group active.

Use `tasks` to find the pending provider. Append its decimal ID and task
generation to the header, separated by spaces, and run an edited draft.
Keep the same owner and schemas. A failed preparation leaves the previous
group running. A successful replacement starts fresh state and invalidates
existing tokens and readers. Rediscover before calling again.
Use `cancel-task ID GENERATION` with the current key to remove the group.
Leaving the world or a guest fault also retires it. A busy provider can
reject replacement or cancellation during a call. Check the current key
before trying again. Never replay an action with an unknown outcome.

For providers, `load_us` measures module and catalog preparation,
`last_us` measures publication and `polls` remains zero. The exchange
invokes handlers on demand. Tools reports `compile_us` and `transfer_us`
for direct Rust submissions. The transfer includes Host preparation.
Use a package to declare imports for calls from a provider.

### Join a Transform from Script

Install the provider and enter a world. For the [award example](../../sdk/examples/reputation/README.md#try-a-console-rule),
run `inapi.help ["gatekit/reputation/adjust",1]`. Check the world, token,
contract generation and cancellation permission. The token identifies the
publisher's registration. The rule has a separate owner and task key.

Connect Tools and paste [transform.txt](../../sdk/examples/reputation/transform.txt)
into Script. Use `:transform sample/rule` on the first line and a complete
Rust crate with one enabled `wasm_transform!` handler below it. **Preview**
shows the compiled operation and contract generation. **Run** checks the
live schema and binds that registration. A missing or incompatible point
cannot accept the rule. Trigger the publisher's action to test delivery.

In `tasks`, find the `Pending` entry whose `transform` names the rule
owner. Use **Inspect** to check the target `operation`. A published rule
runs on demand, so `polls` stays zero. Append the task ID and generation
to the header to replace the handler. Keep the owner and point unchanged.
A failed edit preserves the previous live rule.
To remove it, use `cancel-task ID GENERATION`
with the current pair. A call in progress can reject an edit or removal.
Check the task again before retrying. Committed actions and other
participants survive removal.

Closing Tools leaves the rule running. World exit ends it. Read current
targets again after a transition. A stored snapshot grants no access to
the new world. For a failed task check `error` and the publisher's receipt.

- `Transform provider changed or unavailable` means the original binding
  is gone. Even a matching replacement has a different token. Rediscover
  the point and run a fresh script without the old pair.
- `Transform retired` includes the guest failure. An invalid proposal,
  trap or exhausted fuel invalidates the decision and retires that rule.
  Fix the handler before registering again.
