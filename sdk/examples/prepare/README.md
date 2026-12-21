# Camp Supplies

This project owns the `example/supplies/stock` schema. The
[stock document](Data/Supplies/stock.toml) creates two records, north
with 12 supplies and south with 19. Before launch, the [Rust
guest](lib.rs) receives the resolved counts in the order declared in
[gatekit.toml](gatekit.toml). It creates the record `total` with
`count = 31`. This custom type has no effect on BG3 camp costs.

## Build

Use the SDK's pinned Rust toolchain with the `wasm32-unknown-unknown`
target installed. Run this command in the example directory.

~~~text
cargo build --locked --offline --release --target wasm32-unknown-unknown
~~~

Create the `package` directory and copy
`target/wasm32-unknown-unknown/release/supply_total.wasm` into it.
Use your Cargo target directory if you configured a different one.
With the GateKit CLI on PATH, run the following commands here.

~~~text
gatekit validate gatekit.toml
gatekit package
~~~

Both commands check the guest without running it. Install
`dist/Example_Supplies-1.0.0.gkm` and launch the profile with GateKit.
Inspect the generated record in Resources after Prepare completes.
Changing south to 35, rebuilding and redeploying should yield 47 on
the next launch.

The guest handles only this schema's deterministic CBOR representation.
Counts must be integers from 0 through 65,535. If the sum exceeds that
limit, the guest traps and Prepare rejects the new group.
