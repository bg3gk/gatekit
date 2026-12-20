# Save Probe

Use only a disposable copy of a local save.
It observes two existing GateKit bindings and increments a counter in the
package snapshot when BG3 saves. It never creates a save, opens a game
archive or accesses an engine pointer. Use the Steam 27290467 DX11 or
Vulkan image in the matching Manager profile.

## Build and validate

From the extracted SDK root run

~~~text
cargo test --locked --manifest-path sdk/examples/save-probe/Cargo.toml --target-dir target/save-probe
cargo build --release --locked --manifest-path sdk/examples/save-probe/Cargo.toml --target-dir target/save-probe
~~~

Create an empty `Example_SaveProbe` folder at the SDK root. Copy this
example's `manifest.toml` into it. Copy `target/save-probe/release/save_probe.dll`
there as `Example_SaveProbe.dll`. Package and check the result.

~~~text
.\gatekit-validate.exe --pack Example_SaveProbe Example_SaveProbe-1.0.0.zip
.\gatekit-validate.exe Example_SaveProbe-1.0.0.zip
~~~

## Check save and reload

1. Install and enable the archive in an isolated profile. Keep a separate
   copy of the source slot and check quicksave retention before saving.
   Launch with `--develop` for Host verification receipts.
2. Load an existing save without a probe record. Read
   `GateKit/Player/Mods/example/save-probe/plugin.log` in the selected
   profile's game workspace.
   Expect `Overlapping claim rejected=true` and a binding diagnostic for
   the intentionally overlapping four-byte range. The observer's adapter
   always declines attachment. Key 1 receives client state notifications
   and key 2 receives save protocol phases at the original revision.
   Confirm the campaign is present and the counter reads `Some(0)`.
3. Save once with F5. Check one prepare and one finish with the same
   nonzero ID, unchanged world generation and `read=Some(1)`. A zero ID
   cancels the pending update. Verify the Host's separate `plugin.log`
   receipt against the new archive digest.
4. Reload with F8 and restart into the new slot. Each fresh world should
   see the same campaign and counter. Reopen the original slot and expect
   its own earlier counter. A failed lookup must not select a newer slot.
   Check `expired=true` at withdrawal.
5. Disable this probe and repeat a save with the same profile and another
   active package. Re-enable the probe and check that the unclaimed
   section survived. Test slot replacement and cancellation separately.
   Never infer success from a subscription or a menu frame.

See the [SDK contract](../../README.md#world-and-storage-events)
for callback scope.
