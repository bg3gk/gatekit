# Rust cell compiler

See the [JSON line protocol](../../../../../host/DEVELOPER.md#rust-submissions-in-tools). A cell accepts a Rust expression, a function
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

The long test compiles 64 independent definitions and verifies their
values, the bounded code cache and repeated handler delivery. It reports
elapsed submission times on this machine. These exclude transport and
game costs. The linked-script test compiles a file larger than the panel
editor limit. Both preview and run must reach its last expression. Only
the explicit run may change the stored value.

## State and lifetime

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

The eight most recently used modules stay cached. Active subscriptions
also keep their own code alive. A module owns its Wasmi engine so eviction
and the last handler release its translated functions together. The
compiler retires its private incremental cache before the next build when
the cache exceeds 128 MiB and removes its scratch directory at shutdown.
