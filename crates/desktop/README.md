# GateKit Manager on Windows

[Install Manager](../../README.md#getting-started). The gear next to the window controls opens **Manager settings**. The **Settings** tab inside a profile applies to that profile.

## Network access

Choose **Install service (UAC)** at the first prompt or later in **Manager settings**. Windows asks for administrator approval to install GateKit Network Service for all profiles on this PC. **Skip for now** keeps offline play available. Installing the service leaves both network modes off in new profiles.

With the game stopped, open **Settings → Multiplayer** in the selected profile. Turn on LAN, Internet or both. LAN allows incoming UDP from the local subnet on private networks. Internet allows outbound access. Mods in BG3 share its access. Compare each request with the access shown before starting BG3. The game checks permissions again at launch. A permitted connection can still fail during sign-in or when joining a session.

If access is missing, use **Service settings** to check the shared service. Install or repair it if needed, then use **Repair profile rules** in the profile. Ordinary profile changes require no elevation. Before removing the shared service, turn off networking in each profile and check that no other Manager installation needs it. **Remove service (UAC)** and **Repair service (UAC)** are administrator operations.

## Profiles and load order

**Ctrl+1** opens Overview, **Ctrl+2** Saves, **Ctrl+3** Mods, **Ctrl+4** Settings and **Ctrl+5** Logs. To choose DX11 or Vulkan, open the profile’s Settings tab. **Launch once** lets you override the renderer and startup options for a single session. **Play** uses saved options. **Hide window** allows you to restore the game later with **Show**. **Private desktop** keeps the session on a separate inactive desktop. Both states appear as **Hidden**. Hover over the status to see which one applies.

Use **Mods → Install** to choose a BG3 import or a GateKit package. Choose a GKM for a GateKit package. PAKs and ordinary mod ZIPs use the BG3 installer. The search box and filters preserve global positions, including disabled entries. Clear search and select **All** before dragging a mod or using **Alt+↑/↓**. Modules in one archive can occupy different positions. Removing their bundle removes the entire import. Rows without a number have no user-controlled priority.

Use **Check compatibility without installing** to preview a GateKit package or GKM update. Select a package to inspect requirements, available operation generations, dependent packages and the last startup report. The [package guide](../game/PACKAGES.md#checking-compatibility) explains how to restore blocked mods and distinguish a previous startup from the current session.

To check installed packages, stop the selected profile and choose a disabled GateKit package in **Mods**. Ctrl-click other GateKit packages to include them. **Preview enabling** checks the whole selection together. Review blocked dependencies, restored mods and changes to optional features. Choose **Enable** to apply your selection. You can also enable directly.

Close Manager after preparing a Manager update. On the next start, open **Manager settings** to see the installed version and the last installer report. See the [Manager guide](../game/player.md) for recovery after a power loss or a request to restart. Recovery checks run before opening the main window.

Stop the game and select an executable GateKit package in **Mods**. **Open mod settings folder** opens that package's private storage in the selected profile. A package may keep preferences, logs and other state together. Edit only files identified by its author. If the folder is absent, enable the package and launch the profile first. Manager never creates a replacement folder or opens another profile.

## Moving BG3

Move or reinstall BG3 with your game client first. Stop the profile and open
**Settings → Profile files → Change game folder** or choose **Change game folder**
from the profile’s **…** menu. Select the new folder containing `bin` and `Data`
and choose **Apply**. The old game folder can already be gone. The profile’s
own folder must still be available.

Manager checks the installation and updates the selected profile’s game files.
Saves, mods, load order and settings stay in the profile. If interrupted,
select the new folder again to recover. Repeat for each affected profile.
**Choose game** in **Manager settings** sets the default for new profiles.

## Capture a running game

Choose the profile and open **… → Capture options…**. Select **Screenshot**, **Image sequence** or **GIF** before filling in the fields. The quick actions in the same menu remain available. **Overview → Capture frame** saves a full-size PNG.

| Option | What to enter |
| --- | --- |
| Width and height | Set either limit or both in pixels, from 1 through 8192. Images fit within the limits without stretching or upscaling. Leave both blank for the source dimensions on stills and sequences. A standalone GIF with both blank uses a 1280 × 720 box. |
| Duration | Enter seconds, from 0.001 through 3600. A decimal comma also works. |
| Image sequence | Set milliseconds between frames, from 1 through 3600000. At 250 ms over four seconds, the target is 16 samples. Select **Also save a GIF from the same frames** to include a replay. |
| GIF | Set 1 through 100 samples per second. Five seconds at 10 samples per second requests 50 frames. |

Keep a recording within 1,000 scheduled samples. The service caps numbered images and retained GIF data at 512 MiB each. Select PNG for pixel comparisons. The optional JPEG setting affects the stills only. A companion GIF uses the same original samples.

You can request a screenshot during a recording and switch profiles while files are being written. Each session accepts two stills and one recording at once across all clients. Extra requests can fail immediately. Manager waits for its pending requests before closing.

The profile footer shows pending work and the latest result. **Capture results** lists recent paths, session IDs, missed intervals, errors and color warnings for the selected profile. Manager retains up to 16 recent reports in memory across profiles. **Dismiss** clears that profile's reports and leaves files in place. If a session ends, check the current profile before submitting a new request. The previous request cannot follow a restart.

For automation, pass the session ID from `gatekit -p Study --json status` as `--session ID` on `shot`, `series` or `gif` to require the same launch. Manager resolves and verifies the process. See the [capture guide](../game/capture-color.md) for source limitations, formats and playback.

## Mod conflicts and saved games

With the game stopped, open **Mods → Resources** for the selected queue.
The same button on a GateKit package limits the report to its contributions.
Disabled packages show their supplied files, types, variants and operations. For an
active package, inspect the resolved records and compare competing values
in **Conflicts**. Choose a package and operation for a field or remove its
profile choice. **Outdated choices** lists choices that no longer match.
**Generator output** shows operations from a matching prepared result.
Some changes require a game restart.
**Profile storage** lists retained records even when their owners are disabled.

In **Saves**, select a slot. **Campaign storage** follows the campaign
across branches. **Inspect save** reads the selected archive. Compare saved
modules, world and Story data, observed references, stored records and
activation evidence separately. A retained record can belong to an inactive
package. **View bytes** checks the record digest and shows up to 4 KiB.
**Field choices** lists saved decisions. **Saved resource results** shows
the contributing operations and the final hashes. A name in Story or a
matching composition hash alone cannot establish use in the game world.

Use **Restore configuration** to preview changes. Leave the profile name
empty to use the current profile, or enter an unused name for a separate
profile. Keep the backup option enabled to preserve a copy of the source
slot. Review missing packages and incompatible builds before confirming.
Restoring installed content may leave previously lost objects missing.
Saving without Host can discard GateKit data.

**Conflicts** includes declared issues and overlapping resources. Select a row to review sources, positions, operations and the result of the preview. A normal override or a merged record can be intentional. A conflict indicates an unresolved operation. The preview alone cannot establish that BG3 accepted a particular resource.

To inspect the [Frost example](../../sdk/examples/overrides/package/Changes.toml), search for `Progression/` in **Mods** and select Frost. Check the `SelectSpells[2].Count` field in its record, then search for `SpellList/` to see the removal of `Projectile_MagicMissile`. Both edits belong to the same mod and keep its global position. Clear search to see all of its resources.

Dates use local time. Events in the last seven days show their age. Hover over a date to see the full local timestamp in 24-hour time. Campaign play time is a duration.

## Equipment decisions

In a running GateKit profile, open **Overview → Equipment decisions** or use the profile menu. The inspector needs a provider that publishes equipment visibility. It works with developer mode off. **Back** and **Next** move between recent observations. **Refresh** reads a new snapshot and places unresolved disagreements first.

Each card identifies an actor, item, view, slot and generation in that session. A camera may be unknown. The sample age is measured when the snapshot is requested. Compare the game baseline, package proposals and Host decision. **Applied** shows a write or release confirmed by the provider. **Observed** shows a separate read of the slot. A matching read alone cannot establish which writer changed the value or whether the model reached the screen.

Select an alternative to evaluate it against the recorded inputs. **Save in profile** makes that choice available on the next matching observation. The choice covers the same operation, slot, view, scene and participating package revisions across actors in that profile. It leaves fitting and other properties alone. Different package revisions or participants make an old rule ineligible. **Remove profile choice** returns control to the applicable compatibility rules and default resolver. Refresh after the next observation to see what the provider actually did.

For an interactive foreground launch, press **Ctrl+Shift+F10** in the game. Use **←/→** to change targets, **↑/↓** to preview alternatives, **Enter** to save a preview, **Delete** to remove the rule, **F5** to refresh and **Esc** to close. Hidden and private desktop launches use the external inspector.

Use the current conflict ID for `ID` and a listed contributor for `PACKAGE_ID`. The CLI returns up to 64 entries per page. Refresh the selection if the target or proposals change.

```text
gatekit -p Demo --json conflicts list --page 1
gatekit -p Demo --json conflicts show
gatekit -p Demo --json conflicts show ID
gatekit -p Demo --json conflicts preview ID PACKAGE_ID
gatekit -p Demo --json conflicts apply ID PACKAGE_ID
gatekit -p Demo --json conflicts reset ID
```

Use `baseline` in place of a package ID to keep the game baseline during a disagreement. Once a saved rule takes effect, obtain the new ID before resetting it. An interrupted request can have unknown completion. Inspect the profile choice again before submitting a new request.

## Translating Manager

Manager follows the Windows UI language unless you choose a language in **Manager settings → Appearance**. This selection is independent of the game. The bundled [English catalogue](Locales/en.json) defines the keys and named parameters. Copy any subset of its nested objects to a UTF-8 JSON file named for the language tag. For French, save the example below as `Settings/Locales/fr.json` under Manager home.

```json
{
    "nav": { "overview": "Aperçu", "saves": "Sauvegardes" },
    "date": {
        "hours": {
            "$plural": "count",
            "one": "Il y a {count} heure",
            "other": "Il y a {count} heures"
        }
    }
}
```

Local files can override bundled English and Russian phrases. Saving a new file updates the language picker. A failed reload leaves the current catalogue in place. A regional language falls back to its parent language, then to English. Keep parameter names and translate complete messages so the word order can change. The [Russian catalogue](Locales/ru.json) shows additional plural forms. See [Localisation](../i18n/README.md) for the template syntax.

## Add shortcuts

The first launch offers two independent shortcuts. Choose either, both, or **Dismiss**. Both actions remain under **Manager settings → Add shortcuts**.

- **Desktop** creates `GateKit Manager.lnk` in your Windows desktop folder. It targets the Manager executable with its own icon. If that name already exists, GateKit leaves the existing file alone.
- **Taskbar** asks Windows to pin the open app. Accept the Windows prompt if offered. If the request is unavailable, right-click the running app on the taskbar and choose **Pin to taskbar**. Windows can restrict pinning or require a Start menu entry. See [Microsoft’s pinning requirements](https://learn.microsoft.com/en-us/windows/apps/develop/windows-integration/pin-to-taskbar).

After moving the portable folder, check the target of existing shortcuts. A profile’s **Create shortcut** action makes a separate `Play BG3.lnk` inside its folder.

## Appearance

Choose **Dark**, **Light**, or **System**. Pick a swatch, or enter a six-digit RGB color such as `#A78BFA` and press **Enter** or **Apply**. Manager adjusts the shade used for text and controls to maintain contrast. **Reset** returns to Noto Sans, the dark theme, purple accent and 100% scale. The font buttons preview Noto Sans and JetBrains Mono. Manager uses JetBrains Mono for paths, IDs and diagnostic logs.

Interface scale ranges from 80% to 150% on top of the display’s Windows scaling. In narrow windows **Profiles** opens the profile list over the current page. **Ctrl+F** focuses profile search and **Esc** closes the list. A rotating die marks longer reads and operations. Turning off Windows animations leaves the die stationary.

## Reopening the app

Closing Manager remembers the selected profile by ID. Opening it again takes you to that profile’s **Overview**. **F5** requests a fresh read if an outside change has yet to appear.

Manager stores appearance, the shortcut offer, the last profile ID, and collapsed campaigns in `Settings/desktop.json` under the Manager home. If the file is unreadable, Manager avoids overwriting it. Repair it and press **F5** to reload it.

One Manager window serves each user, Windows session, and physical Manager home. A second launch requests activation of the existing window. Windows may flash its taskbar button if another app has focus. Developers can keep a second portable copy with a separate home. Copies configured with the same `GATEKIT_HOME` address the same window.

## Updating a live catalog

For a quick list, each profile keeps its validated container open until the session and last run have been read. At 32 profiles the reader partitions the work among at most four workers. It checks cancellation between profiles and merges in catalog order before sorting. Mutating layout commands remain serialized. Run `cargo test --release --locked -p gatekit-manager --test portable large_quick_catalog -- --ignored --nocapture` to measure 2,000 real isolated directory layouts without a game or a network connection.

The CLI and desktop call the same Rust operations. `profile list --quick --json` returns profile settings, paths, sidebar order and current sessions. The desktop applies that result before it asks for `saves latest` and `profile summary NAME`. Summary reads the mod and loader inventory without calculating disk usage. The selected profile has priority. Other badge reads run one at a time and yield between profiles. Explicit commands can bypass the background read queue.

One Windows completion port receives directory changes for the home, settings, profile library, attached profiles, tools and source binaries. Ignore frame streams, thumbnail caches and temporary files. Only the committed profile file, session markers, saves, inventories and related records can invalidate the corresponding view. A process wait observes exit even if the final session record was interrupted. Window events for active renderer PIDs cover SDL visibility and replacement.

The bounded queue holds 128 hints. A full queue or incomplete [directory notification](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-readdirectorychangesw) requests reconciliation. A short collection interval combines a burst before the manager reads authoritative state. Notification processing waits through overlapping edits and drags. Missing watch roots are retried even when another profile is generating continuous traffic. Reads cancelled by another selection cannot publish results to the new page.

Keep navigation and scroll handles in the view. Profile IDs survive renames and moves. A save uses its exact slot, including any character prefix. Campaign headers have separate row keys. Before replacing list contents, capture the top row key and pixel offset, then restore by key. A missing item invalidates its selection. A failed read retains the last valid snapshot.

The game can temporarily remove its only Honour Mode archive during a save. A completion marker may also arrive before the file is readable. Manager retries a locked or disappearing slot outside the read queue, with a bounded backoff. Navigation, a newer event or a command cancels the retry. To check this while observing a test session, set `GATEKIT_PREVIEW=observe` and `GATEKIT_EXPECT_OVERWRITE=1`. After the initial capture, overwrite the selected test slot in the game and wait for the updated capture before stopping the session. The exercise checks the selected slot and its new source version.

Library reads never own the profile launch lease or recover a pending import. Only the writer performs recovery under its exclusive lease. A save read checks the archive identity around decoding. Metadata enumeration skips portrait decoding.

### Party portraits

Open a completed save to see its active party. Manager shows the saved screenshot as soon as it is available. It reconstructs faces and visible clothing in the background using the selected profile's game files and ordered mods. The first archive check can take a while. You can keep browsing with the game closed. No Tools or SDK installation is required.

Lighting, hair, temporary forms and modded outfits can differ from BG3. A confirmed disguise can show the character's underlying appearance. When reconstruction fails, Manager uses matching saved or local icons where available. An uncertain host leaves the campaign header without a portrait.

Replacing a save or changing the profile's resources triggers a fresh check. Two image workers and a separate portrait worker share a display cache of up to 96 entries and 32 MiB of decoded pixels. Manager also keeps up to 128 MiB of reusable [portrait data](../game/PACKAGES.md#party-portraits) in the profile's `GateKit/Portraits` folder.

## Shell regression checks

Run `cargo test --locked --offline -p gatekit-desktop --features visual-tests relink_dialog_uses_the_stopped_profile` to check the English and Russian profile menus, recovery prompt, directory field and command parser on GPUI’s in-memory test platform. This check uses simulated catalog rows and never moves BG3.

Use `GATEKIT_PREVIEW=package-update` with the same disposable home, profile marker and two native providers described below. Begin with a managed, enabled `example/patch` 1.0.0. Under the test home prepare `alternate/dist/Example_Patch-1.1.0.gkm` and `second/dist/Example_Patch-1.1.0.gkm`, with `content.variant` set to the corresponding directory name. This exercise disables the patch, previews and applies an update, checks rejection of a second update at the same version, then redeploys the second variant and enables the patch. It needs no save slot.

The hidden `visual-tests` exercise `GATEKIT_PREVIEW=inspect` changes a disposable profile. Set `GATEKIT_HOME` to a dedicated test installation, `GATEKIT_PREVIEW_PROFILE` to its local profile ID and `GATEKIT_TEST_SLOT` to a copied save with an activation snapshot. Place the same ID in `.gpui-inspection` under that home. Prepare two managed providers for the same native module and two contributors to the same field in `example/items/rule`. The exercise switches providers, applies and clears a field choice, draws the resource and storage reports, then previews restoring to the current profile and an unused profile named `Restored-<process ID>`. Set `GATEKIT_TEST_RESTORE` to `current` or `new` to confirm one of those previews with a backup. Input goes directly to the hidden GPUI window.

Run `cargo test --locked --offline -p gatekit-desktop --features visual-tests capture_dialog_tracks_the_profile_on_gpui_test_platform` for the in-memory capture dialog. It checks the profile menu and generated commands in English and Russian, then replaces the simulated session while each dialog is open. GPUI's test platform does not launch a native window, access a player profile or check the pixels produced by BG3.

To test the equipment inspector, use a native provider and independent visibility and placement guests. Check imports and exports, reject forged receipts and verify profile choices. Fixture acknowledgements cover Host logic. Verify the native library and displayed models in a separate game session.

Run `cargo test --locked --offline -p gatekit-desktop` for the window ownership and appearance tests. Build `gatekit-desktop` with the `visual-tests` feature and launch the resulting binary with `GATEKIT_PREVIEW=shell` for synthetic screenshots. The hidden window checks native caption hit tests at every interface scale, compact profile search, the custom color field, and the busy close guard. Images are written under `target/gatekit-ui-tests/unified`. The preview does not create shortcuts, request pinning, or launch games.

Use `GATEKIT_PREVIEW=gallery` for the large synthetic library, or `drag` to check native pointer events and the complete order submitted to the command parser. The `library` preview reads `GATEKIT_HOME` and selects `GATEKIT_PREVIEW_PROFILE` by ID. Set `GATEKIT_PREVIEW_LOCALE` to the initial language. To check an in-place language change, set `GATEKIT_PREVIEW_MOD` to a package ID and `GATEKIT_PREVIEW_SWITCH` to a second language with a distinct translation of `mod.description`. The exercise verifies the new description, selection and unchanged global priorities.

Use `GATEKIT_PREVIEW=idle` with the same home and profile ID to count dashboard renders with directory notifications enabled. The exercise allows four seconds for the dashboard to load, then records five seconds without forcing frames or sending input. Stop any test sessions before measuring a static dashboard. Live session indicators and relative timestamps can legitimately trigger redraws.

For the installed executable, set `GATEKIT_TEST_MANAGER` to its absolute path and run `cargo test --locked --offline -p gatekit-game --lib native_window_and_single_instance -- --ignored --nocapture`. This starts Manager on a non-input Windows desktop with two fresh homes under `target`. It exercises the native caption buttons and process activation, then checks the saved preferences for each home.
