# GateKit SDK for Windows x64

[Try InAPI in Console](INAPI.md) · [Discover operations](INAPI.md#discover-operations) · [Publish an extension](EXTENSIONS.md) · [Rust reference](#browse-the-rust-api)

## Build your first mod

Use a matching Manager and SDK. Start in an empty folder and pick one path.

| Goal | Starting point |
| --- | --- |
| Change resources without code | [Create a data project](PROJECTS.md#author-projects) with `gatekit init --data --id example/lights`. No compiler required. |
| Run a native DLL | [Create a Cargo project](PROJECTS.md#native-projects) with `gatekit init`, or [build two cooperating packages](PROJECTS.md#first-build). A native fault can crash BG3. |
| Run a Wasm task | [Set up a guest](WORLD.md#use-input-from-wasm-at-startup) with `gatekit init` and the `guest` feature. Choose a session task for startup or a world task for character access. |

Run `gatekit package` and install the GKM from `dist/` in a modded profile.
GateKit uses ABI 2. Match [the reference Steam build](rust/reference.rs)
(`gatekit_sdk::REFERENCE_BUILD`) and check the running Host's capabilities.

## Read the controlled character

With one local player offline, wait for world entry to finish. Both calls
return a character whose `uuid()` you can log. In the [Rust reference](#browse-the-rust-api),
open the indicated module and select `Party::controlled` for errors and examples.

| Target | Module | First read |
| --- | --- | --- |
| Native Windows x64 | [inapi](rust/inapi.rs) | `let hero = client.game().party().controlled()?;` |
| Wasm world task or Console task | [inapi::guest](rust/inapi/guest.rs) | `let hero = game.party().controlled().await?;` |

The selection stays with that character across a change of control.
Select again to follow the player. Discard old targets on world exit.
Continue with a [native summary](WORLD.md#read-a-game-summary) or a
[Wasm health watch](WORLD.md#run-a-wasm-task-on-world-entry).
Use [Reputation](INAPI.md#watch-a-change-and-remove-a-rule) to subscribe
before a write, confirm its effect and remove the rule.

## Guides

- [Projects](PROJECTS.md) covers manifests, imported packages and Prepare.
- [Plug-ins](PLUGINS.md) covers lifecycle, batch services, providers, reloads, localization and capture.
- [InAPI extensions](EXTENSIONS.md) shows how to publish, call and observe mod operations.
- [Characters, combat and saves](WORLD.md) includes Story events and storage.
- [Game UI and input](UI.md) covers Noesis controls, inventory, input, trade and dialogue.

## Browse the Rust API

From the extracted SDK root, use the pinned toolchain with
`wasm32-unknown-unknown`. The reference example runs `cargo doc` for both
targets and keeps the paths used by [the catalog](INAPI.md#discover-operations).
With an empty Cargo cache run `cargo fetch --locked` first.

~~~text
cargo run --locked --offline -p gatekit-sdk --example reference
~~~

Open `target/doc/gatekit_sdk/index.html` for native Rust or
`target/wasm32-unknown-unknown/doc/gatekit_sdk/index.html` for Wasm.
Choose **inapi** and look for `Game` or `guest::Game` respectively.
