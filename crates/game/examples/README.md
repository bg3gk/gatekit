# Hidden renderer verification

Set `GATEKIT_HOME` to an extracted Manager with both runtime DLLs and prepare a test profile. Finish initial setup and import a copy of a known save before measuring Continue. Use the installed game's unmodified SDL2.dll when verifying the dispatch table with [Candlekeep](../../candlekeep/README.md).

The observer runs on the interactive desktop. It registers WinEvent callbacks before starting the CLI, then observes the renderer through the launch readiness response. It requests `--hidden --mute` in the existing profile mode and leaves the returned session running by default. Verify the PID and session in the output before taking a shot and stopping it.

```powershell
cargo build --locked --release -p gatekit-game --example observe_hidden
$cli = (Resolve-Path "GateKit/gatekit.exe").Path
$observer = "target/release/examples/observe_hidden.exe"
& $observer $cli $env:GATEKIT_HOME/Profiles/A dx11 continue
& $cli -p A status --json
& $cli -p A shot --size 960x540 --json
& $cli -p A stop --json
```

For repeated measurements, `--trials` verifies and stops each returned session automatically. Each output line contains the session, the elapsed CLI time, window observations and screen statistics. Repeat with both renderer names, both destinations and one Vanilla and one GateKit profile.

```powershell
& $observer $cli $env:GATEKIT_HOME/Profiles/B vulkan menu --trials 3
& $observer $cli $env:GATEKIT_HOME/Profiles/B vulkan continue --trials 3
& $observer $cli $env:GATEKIT_HOME/Profiles/B vulkan --save $slotDirectoryName --trials 3
cargo test --locked --offline -p gatekit-session --lib window::sdl::
cargo test --locked --offline -p gatekit-game --lib session_window:: -- --nocapture
```

## Pointer input on a private desktop

Use `test-pointer VIEW PID X Y --inactive SESSION` with a verified point
in the client area. Take the private view, renderer PID and session ID
from the same launch. Check the resulting game state independently.
A successful post alone cannot establish that the game consumed input.

For SDL menus on an inactive desktop, build the test runtime with
`--features gatekit-session/private-sdl-pointer`. Keep it separate from
distribution builds. With the direct connection field focused,
`test-keys VIEW PID localhost --inactive SESSION` enters the loopback
address. Use `local-ADDRESS` for a private IPv4 address assigned to this
computer. Check the field before connecting and confirm the outcome
in the game logs on both sides.

## Passive observation across launches and visibility changes

Run the observer in a separate terminal on the interactive desktop. It
does not launch or control the game in this mode.

```powershell
& $observer watch 180 > watch.jsonl
```

Before launching, check `ready` and a nonzero `taskbar.Ok.buttons`.
Correlate top-level windows, dialog events and placement with the game PID
from the CLI. Both renderer executable names are monitored. Check every
`foreground` and `focus` event, including brief changes that reversed
between samples. An unresolved process leaves attribution open. Use the
numeric `foreground_hwnd` as a guard for a separate input test.
`cursor_changes` counts sampled position changes, `cursor_events` counts
WinEvent notifications and `input_changes` counts changes to Windows'
last-input timestamp. None identifies the source of a movement.

On Windows 11 the observer reads the primary Explorer taskbar through
UI Automation. Verify `game_pids` against a shown window, then check its
removal on hide. Title-only matches are ambiguous. A missing tree, empty
button set, truncation or observation gap limits the result. The observer
never opens the task switcher. `alt_tab` is null unless Windows exposes
an open switcher through [GetAltTabInfoW](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getalttabinfow).
Neither styles nor taskbar buttons establish its actual contents.

## Interpreting the evidence

- `first_show` and `last` give the renderer rectangle in physical screen coordinates. An off-screen surface remains visible to the compositor for capture. No visible sample should intersect a monitor. The extended style should allow neither activation nor a shell taskbar entry.
- `foreground` and `focused` include events for any HWND owned by the renderer process. The SDL counters separate the rendering surface from other dialogs. The private-desktop unit test checks that explicit focus attempts fail before Show and after Hide and that Show restores input and placement.
- Each screen sample tests up to nine distributed points per output for a completely dark image. No desktop pixels are saved. A dark desktop or an unrelated application can yield a positive count. Inspect `longest_gap_ms` for gaps between samples. Neither out-of-context callbacks nor sampling can rule out a change shorter than their observation interval.
- `taskbar_eligible` counts visible SDL observations lacking the tool-window style or retaining the application-window style. Use passive observation to check Explorer separately.

For port verification, compare the configured port in the session record with `Get-NetUDPEndpoint -OwningProcess` for the returned PID. Repeat with two simultaneous sessions and inspect the Windows Firewall operational log for new application rules. Distinguish application-path Query User entries for the launcher from Windows-managed package rules for each AppContainer. Keep the existing firewall policy and rules intact.

## Save and load operations

Use [the engine commands](../../../findings/save-commands/README.md)
and verify [the exact revision](../../host/STORAGE.md#exact-save-revisions).
For a specific saved slot at launch use `gatekit -p A run --save "Slot"`.
Check the requested slot and archive against the loaded world. Quick load
selects an eligible revision itself. A verified command path in an image
does not enable direct invocation from this tool.

## Testing the F5 binding

Use this input test only on a disposable profile where F5 is bound to quick
save. If the binding is unknown or different, skip the input test.
Start a fresh test level and wait for Running. The view is the private
`GameView/Workspace` folder of that profile. Use the PID and session
returned by this exact launch.

```powershell
$game = & $cli -p A run --hidden --mute --level GustavX:Basic_Level_A --json | ConvertFrom-Json
cargo run --locked -p gatekit-game --example test-keys -- $view $game.pid f5 --session $game.session --new-slot $env:GATEKIT_HOME/Profiles/A
& $cli -p A saves list --json
& $cli -p A stop --json
```

The test pins existing slot files against writing, posts F5 to the verified renderer and waits for the first `.saved` notification in the session. The launch worker issues that notification after both the client and server return from Save to Running. A successful test observes one additional dated slot with a campaign ID while the same session remains active. The new save stays in the test profile.

`marker_ms` and `inventory_ms` measure elapsed time from the start of observation to the marker and the readable slot respectively. Both share a 60-second observation window. A timeout leaves the outcome unknown. Check the Host archive receipt separately.

For a manual or quick save from a standard multi-save campaign, pass
`--from SLOT` to compare the campaign and ordered modules. The new slot
must be a quick save. The guard holds existing slots until the renderer
exits, even if key release, desktop verification or observation fails
after Windows accepts the press. When the guard prints the hold message,
stop the matching session normally from another terminal. Check
`verified_original_files` after exit.

## Portrait comparisons on a hidden renderer

Use a separate Manager deployment and a disposable profile with a copy of a save. In Honour Mode an exit or F5 can overwrite that profile's single slot. Keep the source save outside the test profile.

The default binary uses regular SDL input. To route the [pointer fixture](test-pointer.rs) into SDL for a parked window, build a private media runtime with `cargo build --locked --offline -p gatekit-media -p gatekit-session --lib --features gatekit-session/private-sdl-pointer`. Use the resulting `gatekit_media.dll` as `Runtime/GateKitMedia.dll` only in the separate test deployment. Launch Vanilla with `--hidden --mute` and check the live session and renderer PID. Use `test-pointer <view> <pid> <x> <y>` with physical client pixels from a full-size frame. The fixture validates the process and client bounds. This path leaves the desktop cursor in place. The qualification feature is excluded from the portable archives.

Compare [Tadpole portrait snapshots](../PACKAGES.md) by entity GUID before and after an appearance change. Start the version observation before editing, then the icon observation before confirming. Wait for each observer to detach before starting the next one. Compare the decoded hash with a completed slot after saving. A changed HUD can precede a change to the saved image.
