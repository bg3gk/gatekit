# Prepare generators

A generator lists its owner, a local ID and the exact keys it reads and
writes. Each type must be supplied or required by the owner. The host
orders generators by their reads, including Stats parents. Self-dependencies,
cycles, undeclared types and missing inputs fail before guest dispatch.

A Rust guest targets `wasm32-unknown-unknown` with one private memory, no
imports and no start function. It uses the SDK scratch ABI.

* `gatekit_buffer() -> u32` returns the base of 65,536 writable bytes.
* `gatekit:prepare@1(length: u32) -> u32` receives the byte length of
  deterministic CBOR in that region. The ABI suffix identifies the call
  signature. The input is an array of `[Key, value]` pairs in declared
  order. Only the declared records are visible.
* Replace the scratch contents with a deterministic CBOR array of
  [operations](../../../packages/src/resources/mod.rs) and return its byte
  length. Number operations from zero. Supply every declared output.
  The host assigns ordinals after the owner's static operations and before
  contributions later in content order.

The host discards each instance and compiler after one stage. The code
budget is 1 MiB per guest and 8 MiB across up to 64 generators. Before
compilation the verifier also bounds each module to 4,096 functions and
65,536 declared locals, since small count encodings can expand in memory.
Wasmi's strict compilation limits also apply. The runtime uses the SDK
limits of 4 MiB linear memory and one 4,096-element table. Each direction
of transfer is capped at one scratch region per stage and 2 MiB per graph.
The host counts the array header, keys, tuple headers and each requested
value as resolution finishes it. Ancestors are charged only when explicitly
requested. The host constructs canonical CBOR in declared order after the
input fits and checks output length before copying from guest memory.
Fuel is limited to 10 million units per stage and 100 million per graph.
These are implementation budgets. The sequential graph has one live
guest, and shared budgets prevent every stage from consuming its maximum.

Run the [two-stage test](tests.rs) to measure compilation, fuel, memory
and exact transfer sizes with the pinned toolchain and Wasm target.

```text
cargo test --locked -p gatekit-game --lib prepare:: -- --include-ignored --nocapture
```

The fixture generates a parent record, applies a later static edit and
checks the bytes passed to a child generator. A separate transfer test
fills both directions of the ABI. With the pinned Wasmi, validating and
copying these full buffers took about 1.58 million fuel, leaving over
8 million units for computation. The guest used about 1.19 MiB of linear
memory. Transfer costs alone do not predict the cost of a generator.
The graph test also runs 32 full-size CBOR exchanges and verifies that
another transfer exceeds the shared limit in each direction. A separate
guest fits the individual fuel budget but exhausts the graph allowance
when repeated. The tests cover 64 stages and eight 1 MiB modules at the
compilation boundary, including rejection of the first excess module.

Inventory calls `Plan::inspect`. For activation call `Plan::publish` with
the profile lease, observed generation and a callback to recheck the
generation and input key. Use the returned resolution in the session.

The profile's `GateKit/Prepare` directory holds one immutable group body
and an `active.cbor` reference containing the key, digest and member
lengths in name order. A writer stages a replacement on the same volume
and publishes it by replacing the reference. If interrupted, the next
writer checks the journal against the visible reference and verifies all
affected bytes before reclaiming the inactive group. A cache hit replays
schema and graph validation without executing Wasm. A retained resolution
owns its data independently of the on-disk cache. Publication and engine
adoption are separate operations.
