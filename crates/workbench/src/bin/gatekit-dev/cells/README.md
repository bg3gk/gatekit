# Rust cell compiler

See the [JSON line protocol](../../../../../host/SCRIPT.md#rust-submissions-in-tools). A cell accepts a Rust expression, a function
definition or one owned binding. For example, use `let before = obs;` to
retain a snapshot and `before["events"] != obs["events"]` to compare it
with the next observation. Use `let mut` to allow updates. For strings use
`String` instead of a borrowed `&str`.

## Build and test

Run the following command from the repository root with the pinned Rust
toolchain and its `wasm32-unknown-unknown` target installed.

~~~text
cargo build --locked --offline --manifest-path crates/cell/Cargo.toml --target wasm32-unknown-unknown --release --message-format=json
~~~

Collect the target `.rlib` filenames reported by Cargo's `compiler-artifact`
messages in a single directory. Keep their original names, including
`libgatekit_cell.rlib`. Set `GATEKIT_CELL_LIB` to that directory for local
tests. Use a separate directory for a different build. Active sessions
hold the selected libraries open for reading on Windows.

~~~text
cargo test --locked --offline --manifest-path crates/cell/Cargo.toml
cargo test --locked --offline -p gatekit-workbench --bin gatekit-dev -- --include-ignored --test-threads=1 --nocapture
~~~

The guide test previews the [live examples](../../../../../host/SCRIPT.md#host-owned-rust-tasks)
and every `script` offered by `inapi.help` using the packaged libraries.
The task test compiles a preview, reuses its bytes for activation, edits
the formula and feeds both Wasm modules a snapshot and two crossings.
It checks the editor line number for an invalid replacement. The test
uses synthetic deliveries and does not require a running game.

The provider test compiles the complete [reputation script](../../../../../../sdk/examples/reputation/console.txt).
It checks that preview returns declarations without sending Wasm, a wrong
owner or compile error sends nothing and an edited starting score changes
the transferred bytes without changing operation IDs.

The Transform test compiles the [rule](../../../../../../sdk/examples/reputation/transform.txt)
and one edit. It checks that a switched header or invalid Rust sends
nothing and the edit targets the same contract with an exact task key.

The long test compiles 64 independent definitions and verifies their
values, the bounded code cache and repeated handler delivery. It reports
elapsed submission times on this machine. These exclude transport and
game costs. The linked-script test compiles a file larger than the panel
editor limit. Both preview and run must reach its last expression. Only
the explicit run may change the stored value.

## Host tasks

Submit a `:task` line followed by an async Rust body, or use
`:replace ID GENERATION` with the exact pair shown by `tasks`. A preview
compiles without instantiating the module. The first generated line replaces
the command header so compiler diagnostics retain editor line numbers.
The compiler accepts up to 16 KiB including the header. Task history records
compilation success. Check Host results separately for activation and
execution errors.

The generated `async fn run(start: Value) -> Result<(), String>` binds
`game` to the task transport and ends with `Ok(())`. In a running world,
`let hero = game.party().controlled().await?;` selects the current
character. Await `hero.health()`, `hero.position()` or `hero.snapshot()`
for typed observations. Await `hero.watch_health()` to register a reader,
call `initial()` for its baseline and await `next()` for an update.
The prelude includes `HealthEvent`, `HealthUpdate`, `HitPoints`,
`OpenKey`, `OpenTicket`, `OpenStatus`, `ReactionEvent`, `ReactionUpdate`,
`ReactionKey`, `ReactionRequest`, `ReactionTicket`, `ReactionStatus`,
`ACCEPT`, `DECLINE`, `ANSWER_ALLOWED`,
`REACTION_CONFIRMED`, `YES`, `NO`, `UNKNOWN` and `InApiError`.
A gap invalidates the prior baseline. On `NoWorld`,
await `world()` and acquire a fresh character before subscribing again.

For a [Fair Open task](../../../../../host/SCRIPT.md#await-a-container-opening),
use the `script` from `inapi.help ["character.open_with"]`.
The script matches a single nearby container, emits a reservation,
submits the choice once and awaits delivery with `game.open_wait(ticket)`.
An outstanding action belongs to Host. Dropping the task releases its
receiver and leaves a dispatched command in progress.

For [manual reactions](../../../../../host/SCRIPT.md#await-a-reaction),
use `game.combat().subscribe().await?` before or during the question.
This starts observation and waits for a verified snapshot. While
`tasks` shows `AwaitSnapshot`, no position is available yet. Read
`stream.initial()` on success to check for an already open question.
The script can read changes with `stream.next().await?` after waiting
for an answer with `game.combat().wait(ticket).await?`. Unsubscribing
releases the reader independently of the ticket.

The [SDK guest transport](../../../../../../sdk/rust/inapi/guest.rs)
keeps the bindings independent of the editor. The same SDK declarations
supply methods, examples and operation descriptions. Use these steps
for a new read with the same target and sampling rules as `position`.

1. Define the SDK result record and operation key. Declare the method
   with [`character_query!`](../../../../../../sdk/rust/inapi.rs) and
   include its descriptor in `OPERATIONS`. The declaration supplies the
   native and asynchronous methods and a runnable script.
2. Implement the checked read in the owning adapter and connect it to
   [`Query::character`](../../../../../host/src/player/inapi.rs). Both
   consumers use that dispatch.
3. Test the returned record, stale targets and unavailable data. The
   editor discovers methods from operations with scripts and the guide
   test compiles them. The compiler supplies one context for all reads.

Use `emit` for output and `?` to end the task on error. The startup
value contains the world and an optional controlled target. Package
extensions use `Value`, `json!` and the `event`, `watch`, `next` and
`world` helpers. These waits return `Result<Value, String>`. Handle
`WorldLeft` before waiting for the next world. Registering a new
health or reaction watch or waiting for the next world releases the current reader.

One task owns one future and one sequential InAPI wait. Host resumes the
same guest on delivery. Local values survive across waits and Tools can
disconnect. Ordinary cell variables and handlers live in Tools and are
unavailable inside a task. A burst of immediate built-in requests is
limited to 16, including buffered HP updates. A parked wait resumes with a fresh
allowance on notification. Each poll can emit up to 2,048 UTF-8 bytes,
including line separators. Larger results fail the task. The transfer
buffer is 64 KiB. The import-free Wasm module must fit in 1 MiB.

## Publish a provider

Open the Script tab and paste the [complete example](../../../../../../sdk/examples/reputation/console.txt).
The first line is `:provider gatekit/reputation`. Use your own
`publisher/name` when writing a new provider. It must match the owner of
every operation in the script. The remaining lines define a Rust crate.
The compiler replaces the header with `extern crate gatekit_sdk;` using
the same libraries as async tasks. The SDK's `wasm_provider!` macro
generates the Wasm entry and offline declarations.

Preview and Run compile in Tools. Both check the binary declarations
without invoking the provider. Preview returns `export_count` and the first
16 `exports` in operation order. Only Run sends the module to Host, bound to
the active Tools lease and world. Host validates the module again, invokes
the factory and checks its catalog before publishing anything. Live help
comes from that catalog. The provider may declare its own transform point.
Keep the provider free of imports. Submit a participant separately.

To replace a provider, append its exact task ID and generation to the
header, for example `:provider gatekit/reputation 9 3`. Use `tasks` to get
the current pair and `cancel-task 9 3` to stop that generation instead.
See the [exercise](../../../../../../sdk/examples/reputation/README.md)
for calls, subscriptions and corrections. Providers share the 16 KiB
source and 1 MiB module limits with tasks. Supply only trusted local Rust.
The compiler can read local files. Game-side execution is import-free and
does not need a running compiler.

## Contribute to a Transform

Use `:transform sample/rule` followed by a complete Rust crate with a
single `wasm_transform!` callback. Choose a unique owner for the rule.
Use the provider's contract unchanged, including the operation name
and generation. See the [editable rule](../../../../../../sdk/examples/reputation/transform.txt).
The same source and module limits apply as for providers.

Preview reports the declared `operation` and contract `generation`.
Only Run checks that the callback is enabled and matches a live point.
The result and `tasks` identify the rule by `transform`, its target by
`operation` and the task by `id` and `generation`. For an edit append
the current task pair to the header, for example `:transform sample/rule 9 3`.
Use `cancel-task 9 3` to withdraw that generation. Disconnecting Tools
leaves the current rule in Host. A new provider registration or world
requires a fresh rule. The synchronous callback receives a snapshot and
returns a proposal. It cannot wait for an async task or call the game.

## Ordinary cell state and lifetime

Only submit trusted local Rust. Compilation uses the developer's normal
file access. Wasm execution has no imports. Each call gets fresh memory,
a 32 MiB memory limit and a fuel budget. The observation, committed state
and complete transfer limits are 256 KiB, 512 KiB and 1 MiB respectively.
Values must round-trip through JSON with the same Rust type. Use explicit
numeric types when an initializer's return type may change. An inferred
binding keeps the initializer for type checking without running it again.

Each session accepts 64 variables, 64 functions and 16 event names. Use
`:history` for the last 64 submissions, `:stats` for compilation counters
and `:reset` to discard definitions, values and subscriptions. Reset
preserves history and the delivery cursor. Function replacement prepares
dependent handlers before publishing the new scope. A handler can update
bindings in its scope without overwriting later declarations.

The eight most recently used modules and task artifacts share a cache.
Active cell subscriptions also keep their own code alive. A module owns
its Wasmi engine so eviction
and the last handler release its translated functions together. The
compiler retires its private incremental cache before the next build when
the cache exceeds 128 MiB and removes its scratch directory at shutdown.
Tools stops a rustc build after 60 seconds. It retains at most 64 KiB
of compiler diagnostics and returns up to 4,096 characters to the editor.
