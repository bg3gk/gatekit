# InAPI extensions

[SDK](README.md) · [Discover operations](INAPI.md#discover-operations) · [Test a rule](INAPI.md#watch-a-change-and-remove-a-rule)

Use the [typed extension API](rust/extensions.rs) to expose mod state.
[Reputation](examples/reputation/README.md) includes a Wasm provider,
native and Wasm callers and three packages proposing corrections.
Build from the SDK root. In a developer session run
`inapi.help ["gatekit/reputation/read"]` for a callable example.
A registration can exist while no world is available.

## Declare an extension

All providers share step 1. For [Console](#publish-from-console) or
[Wasm](#publish-from-a-rust-guest), continue with the linked examples.
Steps 2–4 use native Rust.

1. Declare a client-side `service!` with a package-qualified name and a
   phase of `query`, `action`, `event` or `transform`. Use `extension!` to add the
   author's Fair or Cheat label and one JSON request example. Each packed
   record supports 1–64 named fields and up to 4,096 bytes. Use `u8`,
   `i32`, `u32`, `i64`, `u64` or fixed arrays of these. In JSON, quote
   every 64-bit integer as a decimal string, including array elements.
2. For a query or action, call `publish` with `export_service!` and a typed
   `extension_handler!`. Each callback receives a `Call` with the caller,
   live world and invocation ID. Retain registration tokens to withdraw
   individual operations using `remove_extension`. The DLL stays loaded.
3. In a running world, call `lookup` from a `KEY_DOWN`, `RESEARCH` or
   `INAPI_WAKE` callback, then `call` on the returned reference. Dynamic
   lookup checks the shared declaration and needs no startup dependency.
   Rediscover after replacement or a world change. A request key for a
   repeatable action belongs in its input. Record the outcome separately
   in the provider so a lost reply can be investigated without resubmitting.
4. For a synchronous correction call `publish_transform` and keep its token.
   In an action, call `resolve` before writing. Each participant registers
   with `participate`, `import_service!` and a typed handler. Supply the old
   participant token to replace a handler. A failed replacement leaves it
   registered. The next decision uses the new set of participants.

Every participant receives the same request including `original: i32`.
Return only `kind: u8, value: i32`. Kind 0 abstains, 1 replaces the value
and 2 requests cancellation. Use zero for unused values. Declare `cancel`
in `extension!` to allow cancellation. Invalid offers or unauthorized
cancellation invalidate the decision. Otherwise cancellation takes priority,
equal replacements agree and conflicting replacements retain the original.
Skip writes for invalid or cancelled decisions. Check arithmetic, target,
revision and `Call::current` at the write. Never wait, perform I/O or call
Host from a proposal handler. Native handlers run in the game process.

## Publish changes and watch a query

Use the event's request record as an exact routing key and its response
as the immutable fact. Call `publish_event` with the export and `None` for a
new source. Pass its current token instead to replace the source. A failed
replacement keeps the old token live.

For a reactive watch, link the event to a query with `with_query`. Publish
the query first. Both declarations must belong to the same package and
have identical key layouts. The [Reputation declarations](examples/reputation/contracts.rs)
use a character's UUID and instance. The provider prepares a decision,
deduplicates its request key and checks the target, revision and arithmetic
before committing. Call `emit` once inside the action under the provider's
state guard. Include the new query result for a linked event. On success
finish installing the corresponding state and receipt before releasing
the guard. On error leave the write unapplied. Delivery can fail after a
commit. Resolve an uncertain outcome through the provider's receipt.

Use `subscribe` for future facts or `watch` for a query snapshot and a
pure predicate. The [Observer](examples/observer/streams.rs) waits for
`next().await` from native callbacks. `initial()` establishes a baseline.
Each later write supplies its own state, so a crossing and a return can
both arrive after one wake. Dropping a pending future cancels that wait.
Drop the reader to discard its position. On `Changed` history was lost.
A new watch recovers current state only. On `Stale` rediscover the source.
See the [observer walkthrough](examples/reputation/README.md#observe-writes-and-crossings)
for Console and gatekit-dev commands.

## Publish from Console

Start a developer session, enter a world and connect `gatekit-dev PROFILE`.
Open Console with **Ctrl+Shift+F12**, switch to the script tab and enter
this complete document. Leave the first line in place.

~~~text
:provider sample/shop
use gatekit_sdk::{self as sdk, extensions::provider::Provider};

sdk::service! {
    pub mod count {
        operation: "sample/shop/count", generation: 1,
        side: "client", phase: "query", description: "Read the stock of bin 1.",
        request Bin { id: u8 }, response Stock { total: u32 }
    }
}

fn shop() -> Provider<u32> {
    let mut provider = Provider::new(|_| 8);
    provider.query(sdk::extension!(count, Fair, r#"{"id":1}"#), |stock, _, bin| {
        if bin.id != 1 { return Err(sdk::inapi::Error::Invalid); }
        Ok(count::Stock { total: *stock })
    });
    provider
}

sdk::wasm_provider!(publish u32, shop, [count]);
~~~

**Preview** compiles the Rust source to Wasm and lists exports. **Run**
asks Host to load it, run the factory and check its live declarations.
In the command tab run `inapi.help ["sample/shop/count"]`. Submit the
returned `console_example` and check for a total of 8. Enter `tasks` for
the provider's ID and generation. Append both numbers, separated by
spaces, to the first line. Change 8 to 15 and run again. Rediscover the
query to read 15 using the new registration. Stop that generation with
`cancel-task ID GENERATION` using the current pair from `tasks`.

Use a free owner name and qualify every operation with it. Compile only
trusted Rust. The compiler can read local files. A `:provider` script can
publish queries, actions, events and correction points. Use a package
for a provider that calls other services. See [the complete award script](examples/reputation/README.md#publish-the-ledger-from-console)
for receipts, a watch, independent clients and replacement failures.

## Publish a summary section

Use `summary_section!` for a small record that readers should see in
[every summary](WORLD.md#read-a-game-summary). Host reads the last publication
without calling your code. Update the record when your source changes.
Use a query instead when each read needs a fresh computation.

Try this [Console provider](#publish-from-console) in a running world.
The action records a fictional guild's badge count for the controlled
character. It changes no game or save data.

~~~text
:provider sample/guild
use gatekit_sdk::{self as sdk, extensions::provider::Provider, inapi::Error};

sdk::summary_section! {
    pub mod badges {
        operation: "sample/guild/badges", generation: 1, policy: Fair,
        description: "Number of badges held by this character.",
        response Count { badges: u32 },
    }
}

sdk::service! {
    pub mod record {
        operation: "sample/guild/record", generation: 1,
        side: "client", phase: "action", description: "Record a badge count.",
        request Set { count: u32 }, response Recorded { count: u32 },
    }
}

fn guild() -> Provider<()> {
    let mut provider = Provider::new(|_| ());
    provider.event(badges::SECTION);
    provider.action(sdk::extension!(record, Fair, r#"{"count":3}"#), |_, ctx, req| {
        let hero = ctx.controlled.ok_or(Error::Unavailable)?;
        let value = badges::Count { badges: req.count };
        let event = badges::SECTION.stage_summary(hero, Ok(value))?;
        Ok((record::Recorded { count: req.count }, Some(event)))
    });
    provider
}

sdk::wasm_provider!(publish (), guild, [badges, record]);
~~~

1. Preview both exports, then Run. In the command tab enter `inapi.summary`.
   The new section is `Unavailable` until the first publication.
2. Run `inapi.help ["sample/guild/record"]`. Submit its `console_example`.
   Wait for the matching successful receipt. Run `inapi.summary` again
   and compare the section's `badges` with the receipt's `count`.
3. Repeat with `{"count":0}` in the action. Zero is a valid count.
   To replace the provider, append the current task ID and generation
   from `tasks` to the first line and Run again. The new registration
   starts without data. Rediscover the action before publishing again.
   Use `cancel-task ID GENERATION` with the current pair from `tasks`.
   The next summary omits the section.

For a [packaged Wasm provider](#publish-from-a-rust-guest), omit the
header and use the package ID as the operation prefix. A successful
action can stage one event. If it already publishes a different fact,
publish the summary in a separate action. To report missing data, pass
`Err(Error::Unavailable)` in place of `Ok(value)`.

In a native provider use the same `badges` declaration. Register with
`badges::SECTION.publish_event(client, sdk::export_service!(badges), None)?`
and keep the token. In the owner's action call
`badges::SECTION.emit_summary(client, token, target, Ok(value))?` with
the full target and the count for that character. Keep the encoded
schema within 512 bytes and the response within four fields and 128 bytes.
These bounds leave room for decoding and compact formatting in a Wasm turn.

## Propose a correction from Console

With Reputation installed, run `inapi.help ["gatekit/reputation/adjust",1]`
in a world. Check the point's `kind` (`transform`), `side`, `mode`,
`cancel` permission and record layouts. Only the publisher can open
the point during its action. Use the publisher's [typed declaration](examples/reputation/adjust.rs)
in a separate script under your own name.

Paste [this complete script](examples/reputation/transform.txt) into Script.
Its first line, `:transform sample/rule`, names the participant.
The body uses the same `wasm_transform!` as a [packaged guest](#propose-a-correction-from-a-rust-guest).
**Preview** checks the compiled import. **Run** requires one enabled
handler and a matching live point. The handler returns a proposal from
owned inputs during the action. It cannot await a task or query the game.

Use `tasks` to find the rule's ID and generation. Append that pair to the
header for an edit or use `cancel-task ID GENERATION` to remove the rule.
Each successful edit gets a new generation. A rule survives disconnect
but expires with its world or the point's registration. Discover the
point again before starting a new rule. [Compare votes and receipts](examples/reputation/README.md#try-a-console-rule)
to check agreement, conflict and removal.

## Publish from a Rust guest

Install the pinned toolchain's `wasm32-unknown-unknown` target. Use a Rust
`cdylib` with the SDK's `provider` feature, the standard library and no
WASI or other imports. Set a `.wasm` entry and the Cargo package name in
[gatekit.toml](examples/reputation/gatekit.toml). From the SDK root run

~~~text
gatekit --project sdk/examples/reputation/gatekit.toml package
~~~

Use [`Provider`](rust/extensions/provider/guest.rs) to register queries,
actions and events. Export one `gatekit_provider` function with
`wasm_provider!`. List all service modules there, including a watch's linked
query and each transform point. The package reader checks the function
signature and reads the operation names and generations from the generated
`.gkops` section without running the guest. Host validates the full catalog
at activation. Inspect installed dependencies with
`gatekit -p NAME --json packages operations gatekit/reputation/adjust`.
Use `inapi.help ["gatekit/reputation"]` for live registrations.

All the provider's operations share one instance and a single state value
initialized on first use in each world. The provider counts as one instance
under the [guest limits](PLUGINS.md#rust-guests). Host supplies the caller, world,
call ID and optional controlled character as owned data. The guest has no
native client. For a correction, return an immutable snapshot from
`transformed`'s preparation step. Host collects the offers after
the guest returns. Check the target and revision again when applying the
decision. A retry can return a saved ticket during preparation.

Return the action response together with at most one staged fact and
its linked query state. Validate before changing state. A rejected request
must leave state unchanged. A trap, malformed reply or failed journal
commit retires the provider and ends its readers. Its private mutations
become inaccessible. Keep any required recovery data outside the instance.
Successful [replacement](PLUGINS.md#replacing-rust-guests) starts a fresh instance
with new registrations. Look up references again and start new watches.

## Call another package from a Rust guest

The [Courier](examples/courier/lib.rs) publishes an action with
`Provider::relay`. Its async Rust function calls a provider that can be
native or Wasm. Use the [Wasm provider setup](#publish-from-a-rust-guest). Put the
operations you publish in the first list and the shared service modules
you call in the second list of `wasm_provider!`. The second list generates
optional dependencies. To require an operation at startup, also declare
it as required in `package.contracts.imports`.

1. Call `contract.acquire().await?` to resolve a Query or Action for this
   world. Resolve the result query before submitting a change.
2. Call `reference.send(input).await?` for each typed request. For a
   single lookup and call, use `contract.request(input).await?`.
3. Read the result by key and compare it with a fresh query. After a lost
   reply, check the key before considering another request. A trap in the
   caller can leave a completed write in the other package. Host reports
   `OutcomeUnknown` when a relay fails after the other package accepted
   the action or reported an uncertain result. Never repeat the action
   automatically. A stale reference cannot follow a replacement.

Each await returns control to Host. Issue one lookup or call at a time,
up to 16 per action. Host supplies the calling package's identity.
Calling your own package or forwarding again from the called provider
returns `Busy`.

## Wait for another package from a Rust guest

Use [Lookout](examples/lookout/lib.rs) for a long-lived subscription.
Register an action with `Provider::listener`. Declare the event and its
linked query in the import list of `wasm_provider!`. A native provider
and a Wasm provider can satisfy the same contracts.

1. Capture the target key. Open `WRITTEN.listen(key).await?` for future
   facts or `WRITTEN.observe(key, |score| score.value >= 20).await?` for
   transitions. A watch's `initial()` gives the snapshot at its starting
   cursor. An initially true predicate produces no entry.
2. Save `ctx.call.id` in your package and call `ready.started(output)?`
   with the typed response. Await `next()` in a loop. Host acknowledges
   the starting action when the first wait is armed. Local variables stay
   in the guest across notifications. Start a separate listener for each
   independent wait. Opening a new cursor in the same listener supersedes
   its previous position.
3. Process each delivered row in order. A fact carries the original call
   ID. A query issued from the continuation can already see a later write.
   Use the transition's own state for the crossing. On `Changed`, report
   the gap and open a fresh watch. On `Stale`, rediscover the provider.
4. To stop one listener, call `extensions::consumer::cancel(id).await?`
   from another action in the same guest. Replacing the listener package
   or leaving the world retires its waits. Save any required results
   before replacing the package.

Only SDK requests can suspend these handlers. Host resumes a parked wait
on notification. It supplies no general Rust executor, timer or WASI
imports. See the [walkthrough](examples/reputation/README.md#follow-from-wasm)
for starting, observing and cancelling two readers.

Host admits up to 32 parked guest listeners per package within 256
pending waits shared with native readers in a session. An event keeps
64 writes across all keys. Writes for other keys can therefore cause
a gap. Each listener receives at most one matching row per delivery
boundary and can make up to 16 requests per continuation. Count lookups,
opens and cancellations, and leave one request for the next wait.
Remaining rows arm the next delivery. If a continuation fails after submitting
an action, check the listener's `plugin.log` for an unknown outcome and
reconcile the request by key. The start receipt cannot report later faults.

## Propose a correction from a Rust guest

The [Bonus](examples/bonus/lib.rs) package uses
`wasm_transform!(adjust, ADJUST, offer)` to declare a required dependency
and a separate callback. Its handler receives a `Call` and the same typed
snapshot as every native participant. Return a `Proposal` from these inputs
alone. The callback has its own instance under the [guest limits](PLUGINS.md#rust-guests).
To withdraw the offer, pass `false` as the fourth argument and
[reload the package](PLUGINS.md#replacing-rust-guests). Keep the service declaration
and callback in the module. To change the offer, reload a new handler
with the same declaration.
