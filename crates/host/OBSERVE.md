# Console queries and world actions

[Connect](DEVELOPER.md#connect-to-the-game) · [Console and JSON commands](DEVELOPER.md#query-the-controlled-character) · [Live help](DEVELOPER.md#inapi-catalog)

## Start with a summary

Run `inapi.summary`. In Console, an ellipsis marks shortened names or
omitted values in `text`. Open **Inspect** for the full result.
`gatekit-dev` returns both forms. Check `hero`, `health`, `position`
and `nearby` independently for `error`.

| Field | How to use it |
| --- | --- |
| `hero` | Copy with **Ctrl+C** into the brackets of `inapi.character.snapshot []`. Keep `player` for control checks. |
| `nearby` | `total: 0` means an empty search. Check [`truncated`](../../sdk/WORLD.md#read-a-game-summary) before inferring absence. Use `characters` for a [batch](#find-nearby-characters-and-world-containers) or `containers` to [open a container](#open-a-placed-container). Reject zero UUIDs and discard rows on world exit. |
| `sections` | Check `sections_error` for incomplete discovery. On `Capacity`, [page through all publications](#inspect-the-controlled-character). Check each row for `error` before reading `value`. |

The summary reads up to four [published sections](../../sdk/EXTENSIONS.md#publish-a-summary-section)
without calling their publishers. Identify a row by `owner`, `operation`
and contract `generation`. Interpret `value` with `description` and `fields`.
Compare revisions only within one world and token. Section tokens,
revisions, publication ages (`age_micros`) and 64-bit values are decimal
strings. Look for `"section":"inapi.summary"` in `inapi.help` to find
the schema and source.

## Inspect the controlled character

Copy `hero` from the summary into `inapi.inspect []`. Replace the sample
target below with yours. You can also pass just its world, UUID and
instance. Keep the same target for the entire inspection.

~~~text
inapi.inspect [{"world":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"}]
~~~

~~~jsonl
{"op":"call","name":"inapi.inspect","args":[{"world":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"}]}
~~~

Use **Inspect** to open `components`. Each entry names a result field
and gives its source, description and layout. An error leaves component
presence unknown. Follow `operations[].details` to read the conditions
for a character operation. The list describes type support. It neither
checks whether you can act now nor performs any action.

For a complete list of publications, start on the first inspection page
even if some rows appeared in the summary. Choose **Next** or press
**Ctrl+J**. In `gatekit-dev`, pass `hero` and the returned `next` object
as the two arguments of each subsequent call. Stop when `next` is null.
Keep all 64-bit integers as decimal strings.

Each page samples the hero again. Values can change between pages.
On `Changed`, discard the list and start again with the original target.
On `Stale`, discard the old target and request another summary.

## Discover a package operation

When [live help](DEVELOPER.md#inapi-catalog) outgrows one Console entry,
use its index of details commands or pass a package ID to narrow the list.
If two generations share a name, specify the generation from the index.
For example, look up the [Reputation operations](../../sdk/examples/reputation/README.md).

~~~text
inapi.help ["gatekit/reputation"]
inapi.help ["gatekit/reputation/read",1]
inapi.help ["gatekit/courier/award",1]
~~~

To inspect just the read operation in `gatekit-dev`, send

~~~json
{"op":"call","name":"inapi.help","args":["gatekit/reputation/read",1]}
~~~

Use the returned `console_example` or send the `gatekit_dev` object as
one line. Both invoke the registration named in the first argument with
its current token, world and a request object. Substitute live values
where the example illustrates a target. A token expires on removal.
Rediscover after changing worlds or sessions. Use exact field names and
array lengths. Write 64-bit integers as canonical decimal strings and
smaller integers as JSON numbers. In addition to the [command limits](DEVELOPER.md#connect-to-the-game),
developer calls reserve up to 2048 bytes for the worst-case encoded
response inside a receipt. Use the typed SDK for larger records.

Both Query and Action run on the client event thread. The immediate
`queued` reply acknowledges submission. Match `details.ticket` to the
`extension` event in Console or to `result.receipt.details.ticket` in
the `gatekit-dev` action notice. Check for `error` before reading `output`.
If the provider returns its own ticket, use the provider's result query
and a fresh read to confirm the effect.

A lost reply can follow a committed action. Preserve its request key.
If a Wasm caller reports `OutcomeUnknown`, read the original provider's
receipt by key in the same world and provider generation. Do not repeat
the action automatically.

Transform entries document the snapshot and proposal layout. Only the
provider can open that point during an action. To contribute a proposal,
[run a rule in Script](SCRIPT.md#join-a-transform-from-script).

## Follow a package event

With the [Reputation example](../../sdk/examples/reputation/README.md#observe-writes-and-crossings)
installed, enter a world and get the current character's `uuid` and
`instance` from the `read` operation above. Discover the event in Console
with `inapi.help ["gatekit/reputation/written"]` or send this line to
gatekit-dev.

~~~json
{"op":"call","name":"inapi.help","args":["gatekit/reputation/written"]}
~~~

Use `console_example` or `gatekit_dev` to follow facts. For a linked
query, use the examples under `watch` to follow transitions. In both
commands replace the sample key with the two live fields. Keep the
event's token and world. The watch takes a query scalar field and an
inclusive minimum. Here `"value",20` means 20 points or more. For
64-bit fields use a decimal string for the minimum.

| Console | gatekit-dev | First result | Later updates |
| --- | --- | --- | --- |
| `inapi.event` | `extensionEvent` | `queued`, then `Ready` at the current tail | `Fact` with `fact` and `call_id` |
| `inapi.watch` | `extensionWatch` | `queued`, then `Snapshot` with `state` and `matched` | `Entered` and `Left` with the post-write state and `call_id` |
| `inapi.unevent` | `extensionUnevent` | Stops facts | |
| `inapi.unwatch` | `extensionUnwatch` | Stops transitions | |

Wait for `Ready` or `Snapshot` before testing a change. An initially true
predicate sets `matched` without an entry. Keep stdin open in `gatekit-dev`.
Notifications arrive automatically under `result.event` and `result.update`.
Each frontend can follow one event and one watch independently. Stop
commands take no arguments. Disconnecting `gatekit-dev` releases its waits.
Console subscriptions survive hiding the panel. Its bounded transcript
reports discarded notices when the display falls behind.

Each update names its registration, world and exact target under
`subscription`. Positions may skip unrelated keys and unchanged predicate
results. Match updates by `call_id` across streams. A `Gap` ends a reader
that fell behind the 64-write history during setup or overflowed its
queue of 64 matching writes after setup. Open a new watch to
recover current state. Missing facts and intermediate transitions remain
unknown. `Ended` includes the reason. After replacement or world change,
rediscover the event and its live key before subscribing again.
The combined subscription metadata and key must fit 1,536 JSON bytes.
The developer response limit applies separately to each fact or state.

## Read the same character after switching control

Before switching, save the [controlled character](DEVELOPER.md#query-the-controlled-character)
from Console or the `result` object in `gatekit-dev`.

~~~json
{"world":1,"player":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760","revision":4,"age_micros":4453}
~~~

Replace the object inside each array below with your saved object or just
its `world`, `uuid` and `instance` fields. Keep `instance` as a decimal
string without a sign or leading zeros. Converting it to a floating-point
number can change the target. Use the lowercase UUID exactly as returned.

~~~text
inapi.character.health [{"world":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"}]
inapi.character.position [{"world":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"}]
inapi.character.snapshot [{"world":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"}]
~~~

~~~jsonl
{"op":"call","name":"inapi.character.health","args":[{"world":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"}]}
{"op":"call","name":"inapi.character.position","args":[{"world":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"}]}
{"op":"call","name":"inapi.character.snapshot","args":[{"world":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"}]}
~~~

Read `current` and `maximum` HP (integers excluding temporary HP),
position (`x`, `y`, `z` in metres, Y vertical) or both with `snapshot`.
Each call compares two fresh client samples without retrying. The read
is non-atomic. The sample sequence `revision` can advance on every read.

| Result | Meaning |
| --- | --- |
| `Unavailable` | Missing data. A returned zero is a measured value. |
| `Changed` | Samples disagree for the same target, for example during movement. No values are returned. |
| `Stale` | Identity was lost. Select again. Targets belong to one session and expire on world change, even when reloading the same save. |

## Watch a character

Use the saved character for either watch. Switching control leaves both
attached to that instance. Replace sample targets and keys with your
own. Preserve `session`, `id`, `position` and `instance` as decimal strings.

- **Manual in Console or `gatekit-dev`** — save the initial `Snapshot`
  with its `subscription` and `cursor`. In the same client, pass the latest
  `cursor` to `try_next` for one queued update. A null reply means caught
  up. Keep the cursor. Pass `subscription` to `unsubscribe` even after a
  terminal update.
- **Automatic in `gatekit-dev`** — keep stdin open. Check `result.watching`
  and save the initial `result.update`. Match `result.event` to the watch.
  A terminal `result.error` identifies the affected `result.subscription`
  and can accompany a final `result.update`. Stop each watch with its
  own unwatch command.

One automatic health watch and one automatic spatial watch can run
alongside manual readers and action receipts. Disconnecting releases
the connection's readers. Hiding Console keeps its readers.

### Watch ordinary hit points

Use the [saved character and reader keys](#watch-a-character). Start with
`health.current` and `health.maximum` from the snapshot.

~~~text
inapi.help ["character.watch_health"]
inapi.character.watch_health [{"world":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"}]
inapi.health.try_next [{"world":1,"session":"9007199254740993","id":"1","position":"0"}]
inapi.health.unsubscribe [{"world":1,"session":"9007199254740993","id":"1"}]
~~~

~~~jsonl
{"op":"call","name":"inapi.character.watch_health","args":[{"world":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"}]}
{"op":"call","name":"inapi.health.try_next","args":[{"world":1,"session":"9007199254740993","id":"1","position":"0"}]}
{"op":"call","name":"inapi.health.unsubscribe","args":[{"world":1,"session":"9007199254740993","id":"1"}]}
~~~

For automatic delivery in `gatekit-dev`, follow `health` events.
Use the second line only to stop.

~~~jsonl
{"op":"healthWatch","target":{"world":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"}}
{"op":"healthUnwatch"}
~~~

`Changed` supplies the new pair. Temporary HP are excluded. Several writes
may merge before publication. An HP difference alone cannot identify a
cause. On `Gap`, replace the previous baseline with the returned health.
An error inside the update means HP are unknown until recovery. `Ended`
or a gap with both health and error null ends observation of this target.
After a world change, select again and start a new reader. An unverified
source returns `Unavailable`.

### Watch characters around a moving centre

Pass the `inapi.party.controlled` result and a radius in metres.
Start with the `members` from the snapshot. The sphere follows that
character. Use the [same reader throughout](#watch-a-character).

~~~text
inapi.help ["world.watch_characters"]
inapi.world.watch_characters [{"world":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"},15]
inapi.spatial.try_next [{"world":1,"session":"9007199254740993","id":"1","position":"0"}]
inapi.spatial.unsubscribe [{"world":1,"session":"9007199254740993","id":"1"}]
~~~

~~~jsonl
{"op":"call","name":"inapi.world.watch_characters","args":[{"world":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"},15]}
{"op":"call","name":"inapi.spatial.try_next","args":[{"world":1,"session":"9007199254740993","id":"1","position":"0"}]}
{"op":"call","name":"inapi.spatial.unsubscribe","args":[{"world":1,"session":"9007199254740993","id":"1"}]}
~~~

For automatic delivery in `gatekit-dev`, follow `spatial` events.
Use the second line only to stop.

~~~jsonl
{"op":"spatialWatch","target":{"world":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"},"radius":15}
{"op":"spatialUnwatch"}
~~~

Membership follows the [nearby search rules](#find-nearby-characters-and-world-containers), up to 128
characters. Apply `left`, `removed` and `entered` in a `Changed` update
together. Exit rows contain prior positions. Only `removed` confirms
destruction. Motion inside the sphere leaves the set unchanged. A crossing
and return can merge before publication. On `Gap`, discard old membership.
Use the replacement `members`, or treat the set as unknown when
`update.error` is present. `CenterLost` and `WorldEnded` are terminal.

## Find nearby characters and world containers

Paste the result of `inapi.character.position` in place of the example point.
The radius is in metres. A point always refers to the current level, even
when copied from a previous world. The search includes the boundary of a
3D sphere and can include the character at its centre. It uses published
client positions and excludes entities with no transform, offstage
entities and inventory members. Unloaded entities are outside its coverage.
Distance alone establishes neither visibility, path, permission to interact
nor party membership.

~~~text
inapi.world.nearby [{"x":1,"y":2,"z":3},15]
inapi.character.snapshots [[{"world":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"}]]
~~~

~~~jsonl
{"op":"call","name":"inapi.world.nearby","args":[{"x":1,"y":2,"z":3},15]}
{"op":"call","name":"inapi.character.snapshots","args":[[{"world":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"}]]}
~~~

One search returns `characters` and `containers` arrays. Each row includes
`world`, `uuid`, `instance` and `x`, `y`, `z`. Use a character row directly
with any single-character query. The all-zero UUID signifies no published
UUID. Property queries require a UUID. Keep the instance string intact and
discard all rows on world exit.

For a batch, replace the **inner array** in the second command with the
entire nearby result or its `characters` array. In the panel press Ctrl+I,
select `characters`, copy with Ctrl+C and leave the explorer before pasting.
In Tools use the object under `result` as the only element of `args`.
Only characters are sampled. One fresh Host request returns `rows` in
input order. Each has a `target` and either a `snapshot` or an `error`.
Match the target across searches because traversal order can change.
An empty array gives an empty batch. A saved search from a previous world
fails with `Stale`. An explicit array can include a stale target alongside
valid ones. Check each row, including for `Changed`.

In detailed help, `output_fields` describes the SDK row for a list operation.
`Capacity` means the query exceeds the SDK row limit. For requests or
replies over the [client limits](DEVELOPER.md#connect-to-the-game),
reduce the radius or pass a subset of rows. Each call samples the game anew.

## Match a ticket to its receipt

In `gatekit-dev`, keep stdin open and register the **returned ticket**
once. A connection can wait for one ticket of each kind independently.
A retained ticket can already be complete when you register.

| Command | `result.event` | Ticket fields | Stop listening |
| --- | --- | --- | --- |
| `openWatch` | `open` | `world`, `id` | `openUnwatch` |
| `reactionWatch` | `reaction` | `world`, `session`, `id` | `reactionUnwatch` |
| `activationWatch` | `activation` | `world`, `session`, `id` | `activationUnwatch` |

Check `result.watching` and the echoed `result.ticket`. On the matching
event, compare every field of `result.receipt.ticket` and read
`result.receipt.status` or `result.receipt.error`. Disconnecting drops
all listeners. A stop command drops only its listener and returns
`watching: false`. Neither cancels the action.

## Open a placed container

Read `kind` and `summary` in `inapi.help ["character.open_with"]`.
**Fair** means the character can walk to the container and the usual
game checks, costs and consequences apply. For a Rust task, see
[Await a container opening](SCRIPT.md#await-a-container-opening).

Use the current `inapi.party.controlled` result including `player`. In the
nearby search match the desired nonzero UUID in `containers` and proceed
only if exactly one row matches. Replace the example actor and container
with those results. Keep `instance`, `session` and `id` as decimal strings.

For safe delivery, first reserve a key with `inapi.open.key`. This does
not issue a game command. Substitute the returned key for the third
argument below. Save the full argument array **before** sending
`inapi.character.open_with`. Use the returned ticket for status.

~~~text
inapi.open.key []
inapi.character.open_with [{"world":1,"player":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"},{"world":1,"uuid":"11223344-5566-7788-99aa-bbccddeeff00","instance":"108086395351860761"},{"world":1,"session":"9007199254740993","id":"1"}]
inapi.open.status [{"world":1,"id":"1"}]
~~~

~~~jsonl
{"op":"call","name":"inapi.open.key","args":[]}
{"op":"call","name":"inapi.character.open_with","args":[{"world":1,"player":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"},{"world":1,"uuid":"11223344-5566-7788-99aa-bbccddeeff00","instance":"108086395351860761"},{"world":1,"session":"9007199254740993","id":"1"}]}
{"op":"call","name":"inapi.open.status","args":[{"world":1,"id":"1"}]}
~~~

### Recover a missing Open ticket

The panel and external clients share the developer session. Reserve a
separate key for each intention. Installed packages have their own keys.
If the connection drops, reconnect to the same Host session and world.
After a lost reply or a `Busy` error before receiving a ticket, keep the
key and resend only the saved `open_with` request. If Host accepted it,
the same key and choice return the original ticket even after completion.
Changing actor, player or container on an accepted key gives `Conflict`.
Host keeps up to 128 tickets and 128 unused keys. Evicted keys return
`Stale`. Discard keys and tickets when the world changes or Host restarts.
Neither eviction nor a missing reply proves that the action failed.

### Verify the opening

To receive a [terminal receipt](#match-a-ticket-to-its-receipt) in
`gatekit-dev`, register the Open ticket. A retired ticket can give
`Stale` instead of a status.

~~~jsonl
{"op":"openWatch","ticket":{"world":1,"id":"1"}}
~~~

To stop listening, send

~~~jsonl
{"op":"openUnwatch"}
~~~

The ticket records acceptance. Use `inapi.help ["open.status"]` to interpret
the executor response, observed effects and current state. A status read
after dispatch and completion requests fresh world and UI samples. Inspect
both sample times on a later read. After an ordinary close, check that
both fresh `world_now` and `ui_now` are false before deliberately opening
again. A null sample is unknown. The engine supplies no ticket ID for
distinguishing another interaction by the same pair.

### Reopen or cancel

For a **new** attempt reserve a new key or use the shorter command below.
Every `inapi.character.open` call requests a new action, even for the same
pair. Never use it or a fresh key to recover a lost reply or an uncertain
outcome.

~~~text
inapi.character.open [{"world":1,"player":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"},{"world":1,"uuid":"11223344-5566-7788-99aa-bbccddeeff00","instance":"108086395351860761"}]
~~~

~~~jsonl
{"op":"call","name":"inapi.character.open","args":[{"world":1,"player":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"},{"world":1,"uuid":"11223344-5566-7788-99aa-bbccddeeff00","instance":"108086395351860761"}]}
~~~

To cancel, supply the original ticket. A dispatched action can still
take effect. Later evidence can update `Cancelled` or `UnknownCompletion`
tickets without changing the terminal state.

~~~text
inapi.open.cancel [{"world":1,"id":"1"}]
~~~

~~~jsonl
{"op":"call","name":"inapi.open.cancel","args":[{"world":1,"id":"1"}]}
~~~

## Check which reaction controls are shown

For one local player offline, enable **Ask** for an armed Opportunity
Attack. Copy `player` from `inapi.party.controlled` in place of `1`.
The two reads below leave the question open.

~~~text
inapi.help ["view"]
inapi.view [1]
inapi.combat.reactions []
~~~

~~~jsonl
{"op":"call","name":"inapi.help","args":["view"]}
{"op":"call","name":"inapi.view","args":[1]}
{"op":"call","name":"inapi.combat.reactions","args":[]}
~~~

`inapi.view` reads the latest observation of the player's reaction popup.
The first request starts observation and can return `Unavailable` until
Host has checked both the server and the UI. An unknown player or an
unverifiable source also gives `Unavailable`. Only a successful response
with `question: "0"` establishes that neither control was shown. In that
case `reactor` is null. When only decline is shown, `option` stays `"0"`.

Compare `player` and `reactor` with the full offer, then `world`, `session`
and `question` with its `choice`. When `accept` is true, also compare
`option`. Keep session, question and option as decimal strings. The reads
can span an update. Discard mismatched pairs. The two visibility flags
`accept` and `decline` do not establish what reached the screen or which
answers are allowed. Use the [full offer](#answer-an-opportunity-attack)
for cost and answer eligibility.

## Follow an Opportunity Attack question

Enable **Ask** for the single armed main-hand option in a running local
offline world. The [Rust task](SCRIPT.md#await-a-reaction) starts observation and
waits for its first snapshot. The direct commands below return immediately.
If Host is still connecting, `inapi.combat.subscribe` can return
`Unavailable` without creating a reader.

Subscribe before the question or while it is open. Keep
the same Console or `gatekit-dev` connection. For each reader, pass its
returned `cursor` to `next` and its `subscription` to `unsubscribe`.
Replace the sample identities and positions below with the returned
objects. Keep session, id and position as decimal strings.

~~~text
inapi.combat.subscribe []
inapi.combat.next [{"world":1,"session":"9007199254740993","id":"1","position":"0"}]
inapi.combat.unsubscribe [{"world":1,"session":"9007199254740993","id":"1"}]
~~~

~~~jsonl
{"op":"call","name":"inapi.combat.subscribe","args":[]}
{"op":"call","name":"inapi.combat.next","args":[{"world":1,"session":"9007199254740993","id":"1","position":"0"}]}
{"op":"call","name":"inapi.combat.unsubscribe","args":[{"world":1,"session":"9007199254740993","id":"1"}]}
~~~

The initial `Snapshot` captures state and position together. Its `offer`
is null if empty. An unavailable source returns an error. Read one queued
update at a time and advance only with the returned cursor. A null reply
means caught up. `Appeared` supplies the offer and `Changed` replaces it.
Both use the same fields as a row of `inapi.combat.reactions`.
`Ended` includes the last offer. Host infers these transitions from its
observations and leaves the cause unknown.

On `Gap`, discard earlier state. Use the supplied snapshot or treat state
as unknown if `error` is set. Continue with the new cursor. Disconnect
or a world change retires the affected readers. Stopping delivery leaves
other readers and answer tickets intact. Use `reactionWatch` with an
answer ticket to [check the outcome](#verify-the-answer) separately.

## Answer an Opportunity Attack

For a single local player offline, equip a melee weapon and enable
**Ask** for Opportunity Attack. This operation covers a single armed
main-hand option, `Interrupt_AttackOfOpportunity`. Host reads the option
and its definition in the running game. A mod can change the applicable
action or cost while keeping the same Interrupt identifier.
When an enemy leaves reach, check the current offer. The Console and
`gatekit-dev` share the same Host operations and delivery keys.

~~~text
inapi.help ["combat.reactions"]
inapi.combat.reactions []
inapi.combat.key []
~~~

~~~jsonl
{"op":"call","name":"inapi.help","args":["combat.reactions"]}
{"op":"call","name":"inapi.combat.reactions","args":[]}
{"op":"call","name":"inapi.combat.key","args":[]}
~~~

An empty list means no current manual offer. An automatic or disabled
reaction does not create a manual choice. `Unavailable` means Host cannot
verify the source. `Ambiguous` means no unique choice. Check the player,
combat, event, reactor and provoker. The server and UI observations can
arrive separately. A compound question is unsupported.

Read `definition` for the Interrupt identifier and `action` for the expected
action, or null if unknown. `points` is the current balance in Reaction
Points. With `cost_state: "ReactionPoints"`, `cost` is a number, including
zero for a free option. With `Unknown` or `UnsupportedResource`, it is null.
Host withholds an unadjusted price if the character has a resource block,
consumption multiplier or reduction prevention boost. This conservative
check also covers conditional boosts and boosts affecting other resources.
`available` reports the game's availability. Check `can_accept` and
`can_decline` independently. A blocked answer has an `accept_reason` or
`decline_reason`. For example, this partial result still permits decline.

~~~json
{"available":true,"cost_state":"Unknown","cost":null,"points":1,
 "can_accept":false,"accept_reason":"UnknownCost",
 "can_decline":true,"decline_reason":null}
~~~

### Submit one answer

Copy the complete `choice` object from the intended row
and the key from `combat.key`. Keep all decimal strings intact. Replace the
sample values below with those two objects. Save the exact command before
delivery. **Run one answer only.** Both are **Fair**. Host rechecks the
original question, option and definition, then invokes the game's normal response.

~~~text
inapi.combat.accept [{"world":1,"session":"9007199254740993","question":"1","option":"2"},{"world":1,"session":"9007199254740993","id":"1"}]
inapi.combat.decline [{"world":1,"session":"9007199254740993","question":"1","option":"2"},{"world":1,"session":"9007199254740993","id":"1"}]
~~~

~~~jsonl
{"op":"call","name":"inapi.combat.accept","args":[{"world":1,"session":"9007199254740993","question":"1","option":"2"},{"world":1,"session":"9007199254740993","id":"1"}]}
{"op":"call","name":"inapi.combat.decline","args":[{"world":1,"session":"9007199254740993","question":"1","option":"2"},{"world":1,"session":"9007199254740993","id":"1"}]}
~~~

The returned ticket records Host acceptance. On a lost reply, repeat the
saved command with its original key. While retained, it returns the same
ticket. Changing the answer or option under that key gives `Conflict`.
An old question with a new key gives `Stale` even with a new offer visible.
Host retains up to 128 unused keys and 128 tickets. Discard keys and
tickets when the world or session changes.

### Verify the answer

Inspect the **ticket** returned by the answer command. Keep the reserved
key for recovery.

~~~text
inapi.help ["combat.status"]
inapi.combat.status [{"world":1,"session":"9007199254740993","id":"2"}]
~~~

~~~jsonl
{"op":"call","name":"inapi.combat.status","args":[{"world":1,"session":"9007199254740993","id":"2"}]}
~~~

To receive a [terminal receipt](#match-a-ticket-to-its-receipt) in
`gatekit-dev`, register the answer ticket.

~~~jsonl
{"op":"reactionWatch","ticket":{"world":1,"session":"9007199254740993","id":"2"}}
~~~

`Queued` awaits dispatch. `Pending` means sent. `dispatched` counts engine
submissions and `decision` is the requested answer. `Rejected` is a refusal.
Never send a new request to recover `UnknownCompletion`.

`Confirmed` requires resolution, verified balances and continued combat.
Unknown evidence is null.

- **Accept** — check manual use, `actual_action`, `attack_id` and the
  outcome. A miss (`hit: false`) counts. Compare `spent`, the observed
  decrease from `before` to `after`, with `expected_cost`.
- **Decline** — verify no use, no attack and equal balances.
  `expected_cost` and `actual_action` are null on a confirmed decline.

To drop just the subscription, disconnect or send

~~~jsonl
{"op":"reactionUnwatch"}
~~~

To cancel the wait, use the original ticket. Cancellation does not
decline the reaction or undo a submitted answer. Check `dispatched`
even when the state is `Cancelled`.

~~~text
inapi.combat.cancel [{"world":1,"session":"9007199254740993","id":"2"}]
~~~

~~~jsonl
{"op":"call","name":"inapi.combat.cancel","args":[{"world":1,"session":"9007199254740993","id":"2"}]}
~~~
