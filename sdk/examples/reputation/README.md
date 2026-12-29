# Give the controlled character faction points

This example keeps a score for a fictional faction, the Lantern Guild.
A Rust/Wasm guest owns the scores and receipts for one world and one
provider generation. No save, BG3 faction, approval value or engine
decision changes. The provider labels its direct award and correction
point **Cheat** and its reads and events
**Fair**.

Choose one provider for the exercise. [Publish the editable script](#publish-the-ledger-from-console)
to try the operations in a running world or [install the package](#build-and-run)
for activation at launch.

To try a temporary rule alongside an installed mod, start with
[Try a Console rule](#try-a-console-rule).

## Publish the ledger from Console

1. Leave Reputation and Bonus uninstalled. The script needs no other
   package. For independent clients, build and install Observer, Favor,
   Penalty, Courier and Lookout using the commands below before launch.
   Bonus requires an installed provider.
2. Start a developer session on the reference Steam build with one offline player.
   Enter a world, take control of a character and connect
   `gatekit-dev PROFILE`. Open Console with **Ctrl+Shift+F12**.
3. In the script tab enter all of [console.txt](console.txt), including
   `:provider gatekit/reputation`. Use **Preview** to compile it. Check for
   seven exports. The live catalog still has no Reputation operations.
   Use **Run**, then enter `tasks` and `inapi.help ["gatekit/reputation"]`
   in the command tab. Each registration should show `"source":"console"`
   and the same `task` as the provider. Use `task.generation` for edits.
   The top-level `generation` describes the contract shared with clients.
4. Follow [Read, request, confirm](#read-request-confirm) and
   [Try two corrections](#try-two-corrections). The script declares the
   Transform point. Favor and Penalty implement its handlers. Use selector
   5 on both to remove them before testing the original rule again.
5. For a fresh ledger append the current task ID and generation to the
   first line, for example `:provider gatekit/reputation 3 1`, then Run.
   Start [Observer](#observe-writes-and-crossings) and
   [Lookout](#follow-from-wasm) before issuing two awards of 12. Use
   [Courier](#request-an-award-from-another-wasm-package) with keys 1 and
   2. Without Bonus or native corrections the scores are 12 and 24.
   Repeating the first request inside Courier still yields two writes in
   total and one entry at 24.

Observer uses typed lookup at each request. The participant packages,
Courier and Lookout declare optional imports, so they can start before
the script. Host checks the actual schema at use. A saved reference
cannot follow a new registration. Rediscover operations, restart readers
and use fresh request data after each change of generation. Registered
native handlers belong to their own packages and can contribute again
when a matching provider appears.

### Edit or stop the running script

For each edit use the current pair from `tasks`. Try changing
`const MAX_CHANGES: usize = 1024;` to a limit of 1. Run the replacement.
The first award succeeds. An exact retry returns its original ticket.
A second key returns `Capacity`. Restore the original limit and replace
again to start fresh. Omitting the pair attempts a new publication and
cannot take over the current owner's name.

Tools compiles a complete crate and reads export names without starting
the guest. Host prepares a new instance, checks all seven declarations
and runs the operations in the game process. A compile error, failed
preparation or incompatible schema leaves the old instance live.
Closing Tools or Console leaves the provider running. In Console use
`cancel-task ID GENERATION` to stop it. World exit also ends the script.
After cancellation remove the two numbers before starting again.
Retirement discards the private ledger and receipts. It cannot reverse
effects that other clients have already committed.

## Build and run

Install the `wasm32-unknown-unknown` target for the pinned Rust toolchain.
Build from the SDK root so the projects can share their declarations.
Install all four GKM files from their respective `dist` folders in one
modded profile. Reputation supplies the Wasm entry. Observer, Favor and
Penalty are independent native packages.

~~~text
gatekit --project sdk/examples/reputation/gatekit.toml package
gatekit --project sdk/examples/observer/gatekit.toml package
gatekit --project sdk/examples/favor/gatekit.toml package
gatekit --project sdk/examples/penalty/gatekit.toml package
~~~

Start a developer session on the reference Steam build with one offline local player.
Enter a world and take control of a character. Open Console with
Ctrl+Shift+F12 or connect with `gatekit-dev` and the profile path.
The provider works alone. The three native examples need developer mode.
To observe the same stream with a second Wasm package, [install Lookout](#follow-from-wasm).
Try the [Wasm consumer and modifier](#request-an-award-from-another-wasm-package)
separately or install them after the exercises below. The modifier changes
the expected awards as soon as it is active.

## How the guest publishes

The [manifest](gatekit.toml) selects a Wasm entry. The SDK's `provider`
feature enables [typed publication](../../EXTENSIONS.md#publish-from-a-rust-guest).
The [factory](lib.rs) registers the queries, watched event, transform and
action once per instance. The `wasm_provider!` declaration lists the same
seven services for offline discovery. No game pointer, host callback or
native client enters the guest.

Host supplies the caller, world, call ID and an optional controlled target.
The action first inspects the ledger without changing it. A duplicate can
return a receipt immediately. A new request yields a snapshot for every
participant. After collecting proposals Host resumes the action with a
decision. The guest checks control, target and revision again and stages
one fact with the score after a successful write. A new world initializes
an empty ledger on first use.

## Read, request, confirm

In Console, run these commands independently.

~~~text
inapi.party.controlled
inapi.help
inapi.help ["gatekit/reputation"]
inapi.help ["gatekit/reputation/read"]
~~~

Copy the returned `console_example` for `read`. In `gatekit-dev`, use
the JSON request below and then send the returned `gatekit_dev` object.

~~~json
{"op":"call","name":"inapi.help","args":["gatekit/reputation/read"]}
~~~

Each call to `inapi.invoke` queues one delivery. Match its ticket to the
`extension` record in Console results or the action receipt in
`gatekit-dev`. Check for errors before using `output`. The initial
`value` and `revision` are both zero. Check the world and full instance
against the controlled character. The UUID here is an array of 16 bytes
in canonical order.

1. Ask for `inapi.help ["gatekit/reputation/change"]`. In its invocation
   example replace the request's `world`, `uuid`, `instance` and `revision`
   with the four fields from `read`. Keep the operation's own token,
   `"amount":12` and `"key":"1"`. Send it once.
2. The output ticket identifies the provider's decision. Ask for help on
   `gatekit/reputation/result` and invoke its example with `{"key":"1"}`.
   Match the provider ticket and check `applied`, `value` and `revision`.
   With no handlers these are 1, 12 and 1.
3. Invoke `read` again to observe the current score. Repeat the exact
   change through the same client to recover the original ticket without
   a second write. Another caller or different input with key 1 conflicts.

Use decimal strings for 64-bit numbers. Use a fresh nonzero key for
each new request. Reserve keys below 2^63 for manual commands.
Each world and guest generation can retain up to 1,024 accepted keys and
4,096 proposals in total, including rejected decisions. A change that
would exceed either limit returns `Capacity` before staging a write.
Existing receipts still work. Rediscover the operations when the world
or provider registration changes.

## Try two corrections

In Console use `run ["gatekit/favor"]` to discover Favor. Check the
returned package, revision, session, generation and world. Replace the
quoted package ID with that complete JSON object and append a selector as
the second argument. For example, given this **sample** target, the
registration command would be

~~~text
run [{"session":"1","package":"gatekit/favor","revision":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef","generation":1,"world":1},1]
~~~

Use the live target for each package and verify delivery in results.
After registering Favor with selector 1, request
another 12 with fresh target data and a new key. Expect 18 as the change.
Discover `gatekit/penalty`, use selector 1 and repeat with another key. Both
callbacks see 12. They propose 18 and −6, so the conflict leaves 12.
Read the two proposals with `gatekit/reputation/vote`, using the key
and indices 0 and 1. Each result includes a zero-padded ASCII owner,
registration token, kind and proposed value.

| Selector | Effect on the selected participant |
| --- | --- |
| 1 | Favor adds 6 to the request. Penalty subtracts 18. |
| 2 | Propose 6 extra points, matching Favor. |
| 3 | Abstain. |
| 4 | Cancel. This point explicitly allows cancellation. |
| 5 | Remove this handler. Use 1 to register again. |
| 6 | Try a duplicate while registered. Verify the previous handler still contributes. |

Change one selector at a time and inspect the next decision. Check the
original receipt again after removing both handlers. The previous votes
remain available. Result reasons are 0 original, 1 replaced, 2 conflict,
3 cancelled, 4 invalid and 5 score overflow. The last three keep the
previous score and revision. Votes use 0 abstain, 1 replace, 2 cancel
and 3 invalid.

## Try a Console rule

Start with a fresh ledger. [Build and install](#build-and-run) Reputation,
Observer and Favor. Leave Bonus out and keep Penalty inactive. Connect
`gatekit-dev PROFILE` to a developer session in a world and keep control
of the same character. In Console, run

~~~text
inapi.help ["gatekit/reputation/adjust",1]
~~~

Expect `source` equal to `package`, `kind` equal to `transform`,
`available` and `cancel` both true. Compare the request and response
with [adjust.rs](adjust.rs). This client-side Cheat point belongs to
Reputation. Only its `change` action opens it. BG3 approval stays separate.

Use the [live targets](#try-two-corrections) for Favor and Observer.
Register Favor with selector 1. In each row below, use Observer selector
2 once to request 12. Check its log for the key, ticket, matching outcome
and fresh read. In Console, use the `console_example` from
`inapi.help ["gatekit/reputation/vote"]` with that key as a decimal string
and each index from zero to `votes - 1`. Match the owners and values.

| Before requesting 12 | Favor | sample/rule | Reason | Score | Revision |
| --- | ---: | ---: | --- | ---: | ---: |
| Favor alone | 18 | — | 1 replaced | 18 | 1 |
| Run the rule | 18 | 18 | 1 replaced | 36 | 2 |
| Replace the rule | 18 | 24 | 2 conflict | 48 | 3 |
| Cancel the rule | 18 | — | 1 replaced | 66 | 4 |

1. After the first row, paste [transform.txt](transform.txt) into Script.
   **Preview** should show `gatekit/reputation/adjust`, generation 1
   and `activated: false`. Choose **Run**. In the command tab use `tasks`
   to find `transform` equal to `sample/rule`. Disconnect Tools for the
   second row. Both participants propose 18 from the same input of 12.
2. Reconnect Tools. Append the current task ID and generation to the
   first line, for example `:transform sample/rule 3 1`. Change
   `checked_add(6)` to `checked_add(12)` and run again. Check `tasks`
   for the new generation. The next decision has just two votes.
   They disagree, so Reputation applies the original 12.
3. Run `cancel-task ID GENERATION` using the current pair. An old pair
   cannot remove the edit. Check that only Favor votes on the last
   request. Previous receipts still show their original votes.

The script includes the same declaration as Favor and Bonus. Copy it
unchanged when editing the handler. Use `Proposal::Abstain` to skip a
request. An invalid proposal, trap or fuel exhaustion invalidates the
decision and retires the rule. Read the receipt before taking further
action. Use a fresh task after a provider replacement or world change.

## Observe from Rust

Discover `gatekit/observer`, use selector 1 and check the mod log. Selector 2
requests 12 under a fresh key and checks the result against another read.
Selector 3 tries key 1, so run it only after another caller owns that key.
Selector 4 reads the recorded outcome for key 1.

Selector 5 compares the reference saved by selector 1 with a fresh
lookup. Use it after [replacing the guest](#replace-the-guest).

## Observe writes and crossings

Use a fresh world with no corrections. In Observer, run selector 6 to
follow writes and 7 to watch the threshold. Both capture the current
character's UUID and instance once. Changing control leaves each reader on
its original target. Use selector 10 to flush the trace to the mod log.
Look for the initial score and cursor, then `Pending`. Each `Wake` resumes
an async task. Only selector 10 writes the buffered stream trace to disk.

| Observer selector | Reader | Effect |
| --- | --- | --- |
| 6 / 8 | 0 | Start / stop the write stream. |
| 7 / 9 | 1 | Start / stop the first watch for at least 20 points. |
| 11 / 12 | 2 | Start / stop an independent watch with the same condition. |
| 10 | All | Flush up to 8 KiB of trace, active readers and wake timings. |

Run `change` with each amount below. Read the new revision and use a new
key each time. Flush the trace between steps. Match the fact's key and
ticket against `result`. Read the recorded proposals with `vote` when
modifiers participate.

| Amount | Score | Revision | Write | Watch |
| ---: | ---: | ---: | --- | --- |
| 12 | 12 | 1 | 0 → 12 | None |
| 12 | 24 | 2 | 12 → 24 | Enter |
| 12 | 36 | 3 | 24 → 36 | None |
| 0 | 36 | 4 | 36 → 36 | None |
| −17 | 19 | 5 | 36 → 19 | Leave |

Start reader 2 at revision 2. Its initial snapshot already matches the
predicate. It sees just the leave. Stop reader 1 before the final write
to verify that reader 2 continues. An accepted zero award advances the
revision and emits a write. A retry, veto, invalid proposal, overflow or
stale request produces no write. If the reply is lost after commit, check
`result` in the same world and generation. Never retry with a fresh key
to recover a lost reply.

To follow the same key elsewhere, run
`inapi.help ["gatekit/reputation/written"]`. Copy the live token and world
as strings, then replace the sample UUID bytes and instance with the
fields from `read`. For example, with sample token 7 and world 1, use
these Console commands.

~~~text
inapi.event ["gatekit/reputation/written","7","1",{"uuid":[0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,1],"instance":"1"}]
inapi.watch ["gatekit/reputation/written","7","1",{"uuid":[0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,1],"instance":"1"},"value",20]
inapi.unwatch
inapi.unevent
~~~

In a connected `gatekit-dev` session use the same arguments. Keep the
session open to receive updates. The last two commands stop delivery.

~~~json
{"op":"extensionEvent","args":["gatekit/reputation/written","7","1",{"uuid":[0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,1],"instance":"1"}]}
{"op":"extensionWatch","args":["gatekit/reputation/written","7","1",{"uuid":[0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,1],"instance":"1"},"value",20]}
{"op":"extensionUnwatch"}
{"op":"extensionUnevent"}
~~~

The linked `gatekit/reputation/score` query reads the ledger for exactly
that key in the current world. Unwritten keys return zero, which does
not prove a character exists. A history gap ends the native reader with
`Changed`. Start a new watch for a fresh snapshot. Missing facts and
intermediate crossings cannot be recovered from that snapshot.

## Follow from Wasm

Build [Lookout](../lookout/lib.rs) from the SDK root.

~~~text
gatekit --project sdk/examples/lookout/gatekit.toml package
~~~

Install its GKM and Reputation in a fresh modded profile. Leave modifiers
disabled. Enter a world with a controlled character and a zero score. Use
the [read and change commands](#read-request-confirm) above. Look up these
two operations in Console.

~~~text
inapi.help ["gatekit/lookout/follow"]
inapi.help ["gatekit/lookout/status"]
~~~

Copy the live invocation for `follow`, first with `{"mode":1}` for writes
and then with `{"mode":2}` for crossings. Each call starts one listener
on the current character. Check `status` with `{"faction":1}` after each
step. Reading status does not advance either listener. Stop a listener
before starting it again. A duplicate start returns `Conflict`.

| Action | Expected result |
| --- | --- |
| Add 12 twice with keys 1 and 2. | Two writes, one entry at 24. Compare the second ticket with `result`. |
| Add 12 with key 3. | Three writes, still one entry. |
| Send mode 4, then mode 2. | A new watch starts at 36 without an entry. |
| Send mode 3, then subtract 17 with key 4. | The write listener has stopped. The watch reports a leave at 19. |
| Send mode 4. | Both listeners have stopped. |

The event task also requests the score from its continuation. The watch
evaluates the state attached to each write, even when several writes
arrive before delivery. A provider replacement ends the old streams.
Look up the new operations and start new listeners. Replacing Lookout
discards its counters and pending waits while Reputation keeps its ledger.

## Request an award from another Wasm package

Build [Courier](../courier/lib.rs) and [Bonus](../bonus/lib.rs) with
the same SDK. Install both packages alongside Reputation. For the examples
below start a fresh ledger and leave the native handlers unregistered.

~~~text
gatekit --project sdk/examples/courier/gatekit.toml package
gatekit --project sdk/examples/bonus/gatekit.toml package
~~~

1. In Console look up `inapi.help ["gatekit/courier/check"]`. Invoke its
   live example with `{"mode":1}` to read and save the provider reference.
   Mode 2 uses the saved reference. Modes 3 and 4 try an unknown name and
   generation 2 of `read` respectively. Both lookups should fail. These two
   unavailable optional imports in Courier's manifest are intentional.
2. Start Observer selectors 6 and 7 to follow actual writes and threshold
   crossings. Find `inapi.help ["gatekit/courier/award"]` and copy its
   invocation with `{"key":"1","amount":12,"repeat":1}`. Courier resolves
   three services, reads the controlled target and asks for 12 points.
   Bonus proposes 18. After receiving a ticket Courier explicitly resends
   the exact same request and checks that the ticket matches.
3. Courier reads the receipt and reads the character again. Check
   `decided`, `value` and `observed` for 18 and both revisions for 1.
   Independently inspect Reputation's `result` by key and flush Observer
   with selector 10. Expect one write. Run Observer selector 3 to check
   that another caller cannot reuse key 1.
4. Use a fresh key and `"repeat":0` for each subsequent request. Register
   Penalty with selector 1, then 2, then 4, requesting 12 each time. The
   conflict keeps 12 and crosses the threshold. Agreement gives 18. Veto
   leaves the score and revision unchanged. Use `vote` to check each
   contributor's owner, token and proposal.

To replace Bonus, build one feature at a time from the checkout root.
Use the same [reload procedure](#replace-the-guest) with package ID
`gatekit/bonus` and `GateKit_Bonus.wasm`. Use Bonus's own manifest and
the resulting `bonus.wasm` as its entry. Keep the same operation imports.

~~~text
cargo build --manifest-path sdk/examples/bonus/Cargo.toml --target wasm32-unknown-unknown --release --locked --features double
~~~

Remove Penalty with selector 5. With `double`, a request for 12 should
yield 24. With `disabled`, Bonus withdraws its registration, leaving
12 and no votes. To test a failed caller, build Courier with `trap`
and stage `courier.wasm` as `GateKit_Courier.wasm` for `gatekit/courier`.
Its award handler traps after receiving the first ticket. Inspect
`gatekit/reputation/result` by key and read the current score directly.
Never infer rejection from the missing reply or retry automatically.

After replacing Reputation itself, Courier's saved reference should
fail in mode 2. Use mode 1 to acquire a new one. This check needs the
same Courier instance throughout, so run it before replacing Courier.

## Replace the guest

Run Observer selector 1 in the current world and start readers 0 and 1.
Stage the complete unpacked replacement package with `manifest.toml`
and `GateKit_Reputation.wasm` under the connected tool's
`staging.code/gatekit/reputation/`. Keep the installed package intact.
Send this action in `gatekit-dev`.

~~~json
{"op":"action","name":"reload","args":["gatekit/reputation"]}
~~~

Match the ticket to the action receipt and check `committed`. An
incompatible schema keeps the old registrations, waits and ledger.
A successful replacement ends the old readers and starts an empty
ledger, even in the same world. Flush Observer with selector 10 and try
selector 5. The saved reference fails and the new lookup reads zero.
Rediscover the event and start new readers. Check built-in queries
independently.

For isolated tests build one optional Cargo feature at a time with
`cargo build --manifest-path sdk/examples/reputation/Cargo.toml --target wasm32-unknown-unknown --release --locked --features bad-schema`.
Use the resulting `reputation.wasm` as the staged Wasm entry. Remove or
regenerate `index.cbor` in the staging copy after replacing the entry.
An old checksum can prevent loading the candidate. The
`bad-schema` build changes a signed score to unsigned at equal width.
The `replacement` build changes the artifact while keeping all schemas.
The `trap`, `invalid-reply` and `fuel` builds fail after preparing a write.

Host validates the complete guest response before publishing. A trap,
fuel exhaustion, malformed reply or failed journal append retires the
instance. A partial ledger cannot be read and no fact is delivered for
that attempt. Earlier state in that instance becomes unavailable. Recovery
requires a fresh instance, without replaying uncertain actions.

See the [declarations](contracts.rs), [provider](lib.rs),
[ledger](state.rs), [observer](../observer/lib.rs) and
[async readers](../observer/streams.rs). The
[participant](../favor/participant.rs) supplies only a proposal.
