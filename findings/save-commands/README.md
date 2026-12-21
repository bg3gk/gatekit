# Save commands

On Steam 27290467 the UI registers `QuickSaveCommand` and `QuickLoadCommand`
at offsets 580 and 588 (hex). The corresponding delegates load the manager
from `ck:26`. The [offline verifier](../../crates/candlekeep/examples/save_commands.rs) traces
these paths independently from the input listener.

| Operation | Listener action (hex) | Predicate | Manager path |
|---|---|---|---|
| Quick save | B3 | CanSave | QuickSave, normally SaveGame with type 1 |
| Quick load | B2 | CanLoad | QuickLoad, then TryLoad for an eligible index |

These action numbers belong to the decoded event. They do not identify
physical keys. The listener checks client state and the player before
dispatch. Both predicates check the busy flags and further conditions.
The ordinary save path forms a numbered name. Another branch bypasses
that naming path. Quick load examines the current campaign key, timestamps
and a further eligibility field. It cannot promise a particular slot.

## Stock UI bindings

In `Game.pak`, inspect `Mods/MainUI/GUI/Pages`. The controller menus
bind quick save directly. Quick load resolves the command on the UI widget
ancestor in `GameMenu_c.xaml` (lines 179 and 193) and on the named
`shortcutsMenu` in `ShortcutsMenu_c.xaml` (681 and 694). Both pairs
also occur under `GUI/Override/Clairmont/Pages` in `Patch8_HotFix9.pak`.
Check which resource and data context are active in the session.

The pause menu ties enablement to `SaveButton` and `LoadButton`. Check
the main player and host role. Both menus hide quick load for
`IRONMAN_MODE`. The shortcuts menu disables actions according to
`CurrentPlayer.UIData.CanSaveState` and `CanLoadState`. Preserve these
restrictions and any confirmation dialogs.

The keyboard and mouse menu `GameMenu.xaml` opens dialogs through
`OpenSaveGameDialogCommand` and `CustomEvent` with `LoadGameOpen`.
In `SaveGame.xaml`, a new save opens `OpenNewSaveDialog` while overwrite
opens a confirmation for the selected save. Character creation can add
a separate warning. In `LoadGame.xaml`, `LoadSaveBtn` binds to `DoLoad`.

Inspect the declarations with the [XAML reader](../../crates/tadpole/examples/xaml_bindings.rs).
Set `$data` to the retail Data directory.

```powershell
cargo run --locked --offline -p gatekit-tadpole --example xaml_bindings -- "$data\Game.pak" QuickSaveCommand --context 2
cargo run --locked --offline -p gatekit-tadpole --example xaml_bindings -- "$data\Game.pak" QuickLoadCommand --context 2
```

## Separate requests from completed operations

On Steam 27290467 both manual submission paths pass type 0 to
`SaveGame(name)`. Quick save normally passes type 1. The indexed UI
path checks the name in the save index. Opening or cancelling the name
dialog can leave the protocol untouched. For load, follow `DoLoad`
through the selected slot checks to `TryLoad`. Quick load also reaches
`TryLoad`. A slot can be loaded through either route. Its name cannot
identify the command that selected it.

Trace the client protocol message `0x9D` at `Client.SaveProtocol`.
Offsets below are hexadecimal. The direction byte is at +28, the stage
at +2C and the slot record at +30. These stages differ from the SDK
[observer phases](../../crates/host/STORAGE.md#exact-save-revisions).

| Operation | Start | Protocol completion | Application check |
|---|---|---|---|
| Save (+28 = 0) | Stage 0 supplies a name. Stage 1 supplies the serialized revision. | Stage 3 calls `ApplySaveResult`. Check +150, manager +FD, cleared +F9 and the appended index entry. | Match the revision and LSV digest. Require the corresponding finish in the same world. |
| Load (+28 = 1) | Stage 0 supplies the slot identity. Invalidate the old world. | Stage 3 sets manager +FD and clears +F8 without checking +150. | Match the loaded record and LSV. Require both sides Running and a fresh world generation before using restored data. |

In Save Probe, compare the staged counter, the committed read and the
counter on re-entry. A worker can verify an archive before the owning
world accepts the result. A replacement load can invalidate that result.
Keep the trace scoped to one process because the logs append across runs.

## Verify the native paths

Static calls establish neither a safe calling context nor a successful
operation. Do not manufacture input events or call a recovered address
from the presentation thread. Check the [transaction and archive](../../crates/host/STORAGE.md#exact-save-revisions)
separately. A verified load must also activate a fresh world generation.

Use a Candlekeep portable export with reviewed bindings for both retail
images, including `UI::QuickCommands`, `UI::SaveGame`, `UI::LoadGame`,
`Client.SaveProtocol` and the manager methods. The bundled
catalog may lack the research bindings. Run from the checkout with the
export path in `$catalog` and the game's binary directory in `$bin`.

```powershell
cargo run --locked --offline -p gatekit-candlekeep --example save_commands -- $catalog $bin
```
