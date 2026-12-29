# GateKit Manager guide

Use one Baldur's Gate 3 installation for separate games, each with its own mods, settings, saves and logs. On Windows x64, Manager checks compatibility with the [reference Steam build](../../sdk/rust/reference.rs). You can select a different build and inspect any limitations in the game information.

## First use

Follow the [installation steps](../../README.md#getting-started). Use **Vanilla** to omit GateKit packages and the GateKit mod runtime. You can still enable ordinary mods and loaders. For a clean comparison leave those disabled. The minimal media adapter handles shared archives, the intro and launch destination.

Choose DX11 or Vulkan in **Settings**. Use the visible main menu on first launch so you can respond to setup prompts. **Play** uses the stored choices. **Launch once** overrides them for one session. Sound and intro skipping are enabled by default.

The first launch verifies the original game archives. Keep the source installation available. Each profile has private binaries and a small archive index. It does not inherit loose files, loaders or mod folders from the source installation. Import the settings, saves and mods you need explicitly.

### Other builds

An unverified build may crash or fail during startup. Create a separate Vanilla profile without important saves. Select the installation, then run `gatekit game info`. If `isolated_launch` is true and `host` is false, try `gatekit run -p Trial --menu --visible` with your test profile name.

Manager keeps AppContainer and checks the private copies against the selected executables and SDL. The media adapter still needs its original supporting libraries, compatible imports and verified archives. Window concealment requires the supported SDL. New archives or different library layouts can prevent launch.

The game plays the intro. Load saves from the menu at your own risk. Direct save loading, Host, GateKit save integration, developer mode, presentation markers and project deployment require a supported build. A profile with no selected GateKit packages can also use the media adapter. If any are selected, choose Vanilla explicitly to omit them.

## After moving BG3

Stop the affected games. Move or reinstall BG3 yourself, for example through your store client. Keep the profile folder in place. If the profile is inside the old game folder, use **Move** to put the profile somewhere separate before moving the game.

For each stopped profile, choose **Change game folder** in its menu and select the new folder containing `bin` and `Data`. The old installation can be missing. This command changes the game folder for a profile named `Study`.

```text
gatekit profile relink Study --game "E:\Games\Baldurs Gate 3"
```

Manager checks the new installation and updates the profile's private game files and archive index if already prepared. The game archives stay in the new installation. The profile keeps its ID, saves, settings, mods and load order. Check `gatekit profile info Study` for the game path and [build limitations](#other-builds) before playing.

For a store update in the same folder, use `gatekit profile refresh Study`. This rebuilds the prepared private game files even when the executables have the same hashes. To change the default for new profiles use `gatekit game set` with the new folder.

If either command is interrupted, leave private files and recovery records in place and repeat the same command. Manager blocks play until it finishes the pending change. If it reports a conflict, preserve both copies and check for edits before retrying. Manager can also finish a committed package removal during relink without the old game folder.

## Move a profile

Stop the game and note the profile ID in `gatekit profile list --json`.
Select **Move** and choose a new folder under an existing directory on
a local NTFS volume. Allow room for a second copy. For example, to move
a profile named Study to an unused destination, run
`gatekit profile move Study D:\Profiles\Study`. Check the same ID and
new path in the list before playing. Keep the drive connected during play.
If the game installation itself moved, [relink it](#after-moving-bg3).

## Organizing profiles

| Action | Result |
| --- | --- |
| Attach | Open an existing profile directory containing `profile.toml`. |
| Clone | Choose settings, mods and saves to copy. The clone gets a new ID and avatar. |
| Move | Preserve the ID and verify the destination before retiring the original. Allow space for a second copy. |
| Delete | Remove the profile and its private saves. Export anything important first. |

An attached profile keeps its permanent ID and folder in `Settings/profiles.json`. If the drive disconnects, the folder disappears or another profile occupies it, Manager shows the original as **Unavailable** even after a restart. Reconnect the drive or restore the original folder. A discovered copy with the same ID cannot replace it. Use **Move** to change drives and **Clone** for an independent copy. The CLI lists disconnected registrations under `offline` with their IDs and paths.

To start on a different local NTFS drive, pass a new absolute folder to `gatekit profile create` under an existing directory. For an existing profile use [Move](#move-a-profile). A second Manager can check the session with `gatekit status -p ID` and manage another profile while the first is busy. Closing Manager does not release a running game's profile.

`gatekit init -p NAME` and `gatekit profile command NAME` use the permanent ID so a rename cannot redirect an existing project or launch command. The CLI treats 32 hexadecimal digits as an ID. Use the full path for a profile whose display name also looks like an ID. For an unattached external folder supplied by absolute path, the generated command keeps its path.

Drag profiles onto a category or use **Category and notes**. Rename updates the members. Removing the category leaves them under **Ungrouped**. Stop affected games before changing membership. Click a header to collapse it or drag headers to reorder them. **Recent** and **Name** put favorites first within a category. Moving a profile selects **Manual**. Clear a search before reordering.

The icon starts with initials from the first two words. Use **Change icon color** or **Choose image**. Select a miniature in the green strip to reveal a running game's controls, including hidden games.

For automation, `gatekit profile list --json` returns the layout, revision and profile IDs. Create a category with `gatekit profile layout create Research`. Use `gatekit profile layout move ID "@Research"` to append a profile. Use two IDs to place the first before the second, or add `--after`. Prefix category names with `@`. Supply `--expect REVISION` after `layout` to reject a stale edit. Manager keeps the sidebar order in `Settings/sidebar.json` and stores membership in the profile.

An interrupted category edit resumes when the affected workspaces are available again. Manager verifies the original workspace and category for each profile before writing. A different workspace carrying the same profile ID cannot inherit the edit. You can still inspect and stop other games during recovery. If the sidebar file is damaged, Manager reports the problem and displays a temporary layout without replacing the file.

## Everyday actions

To locate a mod's private data, select the package in **Mods** and choose **Open mod settings folder**. The CLI command `gatekit packages settings publisher/package -p NAME --json` returns the path or reports that the folder is unavailable. Add `--open` to open it in Explorer while the profile is stopped. This folder belongs to the package and may also contain logs and internal state. Follow the mod author's guidance before editing a file.

| View | What to do |
| --- | --- |
| Overview | Check the newest dated save, party, mods and loaders. The displayed duration is the save's campaign clock. **Continue** starts the exact slot shown. |
| Saves | Browse by campaign, search or use **Play save**. **Export** copies the original files. Completed saves remain readable during play. A slot being replaced can briefly show its last complete version. Stop the game before importing, deleting or replacing saves. |
| Mods | Manage PAKs, loose files, loaders and GateKit packages. Check [compatibility](PACKAGES.md#checking-compatibility) before installing a package. Clear filters to reorder the full queue. See [packages and projects](PACKAGES.md) for dependencies and restoration. |
| Logs | Check the latest outcome, process modules, frame age and any reason a preview or exception context is missing. |
| Dev Tools | Install, repair or remove the separate toolkit. Opening the tab checks presence and size. **Verify installation** checks every digest. A local ZIP works offline. |

Open **Overview → Equipment decisions** to see why a provider showed or hid an item. The [inspector](../desktop/README.md#equipment-decisions) can preview alternatives and save a choice for this profile. It requires an active GateKit game with an equipment provider. Developer tools are optional.

**Show game** and **Hide** preserve the same process and restore the window position on the interactive desktop. You can hide a game started normally. Closing Manager leaves the game and its worker running. **Stop** requests a normal shutdown.

Use `gatekit status -p NAME --json` to inspect `dialogs` during startup. A native Windows dialog can block progress before the game window appears. Run `gatekit show -p NAME` to answer it. A dialog with `managed: false` may appear on screen even during hidden startup. Respond before hiding again. A prompt drawn inside the game appears in a game capture instead of this list.

Hidden launch keeps rendering outside the monitor area. It cannot isolate errors raised before SDL initialization or on an unguarded thread. Use `--inactive` for a separate research desktop when such windows must stay off the interactive desktop. Switching desktops requires a relaunch.

Changes from the CLI and other windows appear automatically. **F5** refreshes the view. Reconnect unavailable storage before editing a profile. **Open folder** opens the profile, mods, saves or logs in Explorer.

| Keys | Action |
| --- | --- |
| Ctrl+N, Ctrl+F, F2 | Create, find or rename a profile |
| Ctrl+Up or Down, Ctrl+1 through Ctrl+5 | Switch profiles or tabs |
| Ctrl+Alt+Up or Down | Move the selected profile |
| Alt+Up or Down on a header | Move a category |
| Ctrl+L, Ctrl+Enter, Escape | Search the current list, launch, dismiss or request cancellation |

## Reading status

A profile can combine GateKit packages and ordinary mods. **SE** and **NML** identify recognized loaders. **Modified** identifies additional files. **Unknown** means evidence is incomplete. Inspect details for excluded source files, profile changes and detected libraries.

BG3 can reject modules or reset its order. A direct Continue of an unmodded campaign can retain its original list. To change mods on an existing campaign, compare the save's requirements with the selection, open the visible main menu and review BG3's prompt. Create a fresh save and check its recorded requirements.

The overlay indicator detects Steam's renderer module. Check the interactive overlay in the intended window separately. GateKit requests modded achievement eligibility by default for the verified build. Store availability and game conditions still apply. Vanilla leaves the rules to BG3 and installed extensions.

## Files and recovery

`profile.toml` contains editable settings and the permanent ID. Leave the ID unchanged. Edit settings with the game stopped. Use `gatekit profile info NAME --json` for the active paths. `AC` holds the private home and game view. The private BG3 `Mods` folder contains GKM archives alongside ordinary PAKs. `GateKitMods` holds loose packages and installation transactions. Preferences, saves, incidents and captures belong to the selected profile.

After an unexpected exit, inspect the report before cleaning. Relaunching checks for interrupted work. If recovery reports a changed destination, keep both versions for review. The default diagnostic limit is 20 sessions and 1 GiB per profile. Export important captures outside managed diagnostics.

An empty `session.lock` or `GateKit/launching` file can remain after a restart. Manager checks the live lease. Leave these files in place. A running game can outlive its launcher. In this case you can reopen Manager, check status and use another profile. Changes to the occupied profile and its mod library require both the workspace and private game view to be free.

If an update stopped halfway, reopen Manager in the same folder. A CLI command performs the same startup check. Use `gatekit tools status` for the separate Tools installation. GateKit checks the journal and inventories before restoring the previous installation or finishing a committed update. Recovery can resume after another interruption. If recovery replaced the executable you just launched, restart it and review the intended action before running it again.

After requesting a Manager update, close the application to let the installer proceed. The installer waits for the specific process that scheduled the update. Check **Manager settings** or `gatekit --json settings` for the last completed installer report (`last_update`). A process interruption may prevent a new report. Check the installed version before deciding whether to retry. Keep staging files for review if GateKit reports a changed file or an invalid journal.

See the [capture guide](capture-color.md) for screenshots and recordings. The CLI guide covers [launch automation](../../README.md#launch-capture-and-automation) and [storage and isolation](../../README.md#storage-and-isolation).

