# Native binding registration test

This Windows x64 fixture tests ownership with a synthetic component and
an atomic flag. It needs no game, profile or research database.

## Build from the extracted SDK root

~~~text
cargo build --offline --locked --release --manifest-path sdk/examples/binding-check/Cargo.toml --target-dir target/binding-check
~~~

Copy `manifest.toml` and `mode.txt` from this example into a new
`Example_BindingCheck` folder. Copy `target/binding-check/release/binding_check.dll`
there as `Example_BindingCheck.dll`. Inspect the package with
`.\gatekit-validate.exe Example_BindingCheck`.

## Verify registration in a GateKit source checkout

Set `GATEKIT_BINDING_DLL` to the absolute path of the DLL you built and
`GATEKIT_BINDING_SHA256` to its SHA-256 in hexadecimal. The test loads
native code in a child process. Use a trusted build. From the checkout root run

~~~text
cargo test --offline --locked -p gatekit-host --lib player::bindings -- --include-ignored --nocapture
~~~

The Host test derives package identities from [one manifest](manifest.toml).
Each gets its own DLL name, mode file, archive, managed installation and pinned files. The test
reverses the first two packages in a fresh child process. It waits for each
child to exit before removing its private tree because Host keeps DLLs loaded
for the process lifetime.

| Mode | Required result |
| --- | --- |
| source and observer | Both observe the same eight bytes through distinct keys. One adapter attaches. Both receive the first observation exactly once after the queue drains. |
| overlap | The proposed range starts four bytes inside the active range. The error identifies both package IDs, aliases and ranges. |
| exclusive and representation | An exclusive writer and a differently represented read both fail at the same offset. |
| image | The module declaration fails against a different image digest. |
| ordinary | A package without engine provider status cannot stage a binding. |
| reject | An initializer that rejects its own registration leaves no live adapter. |
| rollback | Failure of the second attachment removes the first and verifies its absence. |
| neighbor | The adjacent range remains independently usable after every rejection. |

A synthetic world event retires the original adapter. The remaining observer
takes ownership and receives the next observation alone. A stale publisher
cannot enqueue it. The test checks detachment and verification before shutdown.
A third process aborts startup before READY. Every successful initializer
that registered for SHUTDOWN receives it once after adapter rollback.
Initializers that returned an error receive no further callbacks.
Separate unit tests check client and build restrictions and all-or-nothing
delivery when the observation queue fills.

These checks exercise the package validator, native loader, SDK callbacks and
Host binding ownership. They do not prove game offsets, live callback timing, rendering
or the behavior of DLLs that bypass Host registration.
