# Native responder exchange

Use an x64 MSVC developer PowerShell at the workspace root with the
pinned Rust toolchain and cached dependencies.
The fixture uses two private test directories. No game installation,
SDL library or player profile is needed.

~~~powershell
$env:GATEKIT_NATIVE_PACKAGES = "$PWD\target\native-samples"
$env:GATEKIT_RESPONDER = "$PWD\target\native-responder"
cargo run --locked --offline -p gatekit-workbench --example responder
cargo test --locked --offline -p gatekit-host --lib native_responder_preserves_owner_and_rejects_stale_publication -- --ignored --nocapture
~~~

The [builder](../../crates/workbench/examples/responder.rs) verifies the
ordinary First Light and Observer packages in `GATEKIT_NATIVE_PACKAGES`.
It builds them when both are absent. It compiles [responder.rs](responder.rs)
twice and checks the exports and record layout before staging the two DLLs.

| Root | Contents |
| --- | --- |
| `GATEKIT_RESPONDER` | `GateKit_Second` with the resident plugin and a separate `adjust.dll` |
| `GATEKIT_NATIVE_PACKAGES` | `GateKit_First`, `GateKit_Second` and `Reload/gatekit/second/<sha256>.dll` containing the exact bytes of `adjust.dll` |

Repeat the builder to check both SHA-256 values. It refuses to replace a
conflicting file. Choose fresh directories when the inputs change.

The Host test sends a brightness request to the resident plugin, switches
the answer from 0.25 to 0.125 and restores it. It rejects stale publication
and checks that 130 switches retain one replacement image. This exercises
native dispatch in a test process. It does not measure gameplay or DLL unload.

## Replace a handler in an active world

The [catalog example](../../crates/workbench/examples/responder/catalog.rs)
uses the existing `catalog_changed` phase. Each committed catalog refresh
in an active developer world submits one lamp preview. The provider logs
its suggestion without changing game lighting. The example skips the
initial catalog notification with world generation zero.

Build the two packages and the staging folders in a fresh output directory.
The test exercises both handler variants with missing, duplicate and stale
answers. The builder prints the provider, resident and replacement hashes.

~~~powershell
$env:GATEKIT_CATALOG_PREVIEW = "$PWD\target\catalog-preview"
cargo test --locked --offline -p gatekit-workbench --example responder
cargo run --locked --offline -p gatekit-workbench --example responder -- --catalog
cargo test --locked --offline -p gatekit-host --lib catalog_delivers_once_across_native_publications -- --ignored
~~~

Use an idle test profile with GateKit enabled and a verified save copy.
Record its original package order and selection. Substitute that profile
for `Lab` and choose the renderer to test.

~~~powershell
gatekit -p Lab packages install "$env:GATEKIT_CATALOG_PREVIEW\Example_CatalogProbe"
gatekit -p Lab packages install "$env:GATEKIT_CATALOG_PREVIEW\Example_CatalogRule"
gatekit -p Lab packages enable example/catalog-probe example/catalog-rule
gatekit -p Lab packages operations example/catalog-probe/lamp.adjust
gatekit run -p Lab --develop --inactive --mute --continue --renderer dx11
gatekit-dev Lab
~~~

Use the two staging paths from the connected coordinator. Copy the complete
`ReloadCatalog/example/catalog-probe` directory under `staging.catalog`
as `example/catalog-probe`. Copy `Reload/example/catalog-rule` under
`staging.code` as `example/catalog-rule`. Preserve any unrelated files.
The replacement filename contains the lowercase SHA-256 printed as
`adjust`. Replace `SHA256` below with those 64 digits.

Check `{"op":"results"}` for a nonzero world. Keep the connection, image,
epoch and world unchanged. Submit each command separately. Match the
queued ticket to `result.receipt.details.ticket` on the following
`action` notification. Check the epoch, world, `details.committed` and
`details.revision` before continuing.

| Command | JSON line |
| --- | --- |
| Pin label | `{"op":"call","name":"watchText","args":["example/catalog-probe","preview"]}` |
| Preview | `{"op":"action","name":"reloadCatalog","args":["example/catalog-probe"]}` |
| Release label | `{"op":"call","name":"watchText","args":[]}` |
| Replace | `{"op":"action","name":"reloadResponder","args":["example/catalog-rule","SHA256"]}` |
| Restore | `{"op":"action","name":"reloadResponder","args":["example/catalog-rule","installed"]}` |

Pin the label and subscribe with `:on catalogText obs`. Check the initial
literal, its source language and revision. Match subsequent events to the
committed revision and the plugin reply. Dynamic messages report their
status without running a formatter. Finish with `:off catalogText` and
release the label.

Run a preview first. Then run Replace, Replace, Restore, Replace and
Restore with one preview after each. Before the fifth preview, submit a
replacement with an absent digest (64 zeroes in a fresh staging directory).
Expect a failure receipt and the same active handler. The six replies should report
`0.25, 0.125, 0.125, 0.25, 0.125, 0.25`. Repeating Replace with the same
digest preserves the service revision. Restoring or reusing the same
replacement must not increase the retained image count.

For each preview, match the Host catalog event (kind 8) to its revision
and world. Check the new lines of
`GateKit/Player/Mods/example/catalog-probe/plugin.log`. Expect one
`submit` and one `reply` sharing `world`, `catalog`, `service` and
`ticket`, with `count=1`, `label=Published` and no errors. The service
ticket belongs to the provider. The Developer ticket identifies a
separate publication. Verify the final restore, close the session,
remove the two test installations and their staging files and recheck the
original selection.

### Steam 27290467 observations

With a native provider, a visibility rule and a placement rule active in
`Basic_Level_A`, each renderer produced twelve matched receipts in one
developer connection, epoch and world. There were no level changes,
restarts or save reloads during either sequence. Service revisions for
the six previews were 1, 2, 2, 3, 4 and 5. Each preview produced one
answer with the expected brightness. The missing image left revision 4
active. The five successful responder calls each reported one retained
image occupying 28,672 mapped bytes. This excludes heap usage and the
installed package.

| Inactive renderer | Replace, repeat, restore, replace, restore (ms) | Missing image (ms) |
| --- | --- | ---: |
| DX11 | 7.64, 9.20, 29.43, 26.95, 15.37 | 2.09 |
| Vulkan | 29.73, 11.84, 16.42, 13.34, 20.09 | 1.90 |

Subtract the queued event's `qpc_100ns` from the receipt's and divide
by 10,000. These single sequences measure publication of prebuilt code,
including the wait for the owning boundary. They exclude compilation,
transport to Tools and rendering. The catalog event already existed at
launch. Adding an engine event requires a separate test.

| Loaded module | SHA-256 |
| --- | --- |
| Host | `fd7674167a8fb48539b839795998299c24a669808a2b3c0812f25ad45871424a` |
| Native equipment provider | `9f5808518c549cc2922288daa912c6abab1772fa95b5ae246732f931de0d1581` |
| Probe | `53af39126e8ccb4858457132ac8e16af5d2dcfea19f4408af140a6be95406938` |
| Resident rule | `861c5099b6eace8d5e7a710d7c6c4ae332a060b037a4f8945ae7f0a271840046` |
| Replacement | `3a0555119aca830b02a38cbfaa104b839e1cd6fc4bcd01592be613ff7b1e6b95` |
