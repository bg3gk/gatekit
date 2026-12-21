![GateKit · Map · Extend · Automate](assets/brand/banner.svg)

# GateKit for Baldur’s Gate 3

GateKit is a modding ecosystem for players, mod authors and game researchers.
Run isolated profiles, build native and WebAssembly mods in Rust, and inspect
the running game from one Windows installation.

**Windows x64 · Steam build 27290467 · DX11 and Vulkan**

[Build Manager and the SDK](scripts/README.md) · [Architecture](design/architecture.md) · [MIT license](LICENSE)

Start with Manager. It includes the desktop app, command line, runtime
and optional network service. Players do not need the SDK or Tools.
For development use the matching SDK.

**Alpha 0.1.0-alpha.2** uses draft formats incompatible with earlier
builds. Keep the previous installation and back up the complete profile
while the game is closed. Test this build in a separate folder with a
new profile and copies of your saves.

## Getting started

1. Extract the entire Manager ZIP to a writable local NTFS folder, inside or outside the game installation.
2. Open **GateKit Manager** and check the detected game using the gear button. Private profiles require Steam build 27290467.
3. Select **New profile**. Vanilla omits Host. Import a copy of a save if needed.
4. Choose DX11 or Vulkan in **Settings**. Press **Play** and complete setup in a visible window. The game can stay open after Manager closes.

- [Shared mod order](crates/game/PACKAGES.md#one-queue-per-profile), [BG3 mods](crates/game/PACKAGES.md#ordinary-bg3-mods) and [GateKit packages](crates/game/PACKAGES.md#gatekit-packages)
- [Translation catalogs, overrides and BG3 export](crates/i18n/README.md)
- [Saves and campaigns](crates/game/PACKAGES.md#saves-and-campaigns)
- [Manager appearance, shortcuts and portable settings](crates/desktop/README.md)
- [Developer tools and release builds](scripts/README.md), [SDK](sdk/README.md) and [projects](crates/game/PACKAGES.md#mod-projects)

### Install a mod

Use **Mods → Install** in the profile. A managed GKM stays in the profile's private BG3 Mods folder. You can also copy a GKM there while the profile is stopped. Manager selects new archives automatically, checks dependencies and remembers explicit disablement by package ID. Ordinary PAK imports start disabled. Keep only one active provider of each module.

## Game and profiles

Manager searches Steam and GOG. Select the folder containing `bin` and `Data` to override detection. For inspection of other builds use `game set PATH --trust-local`. This does not enable launch.

Run `gatekit.exe` from the extracted folder or use its full path. After [developer setup](#projects), open a new terminal to use the short name from any directory.

```text
gatekit game set 'D:\Games\Baldurs Gate 3'
gatekit game info --json
gatekit profile create equipment
gatekit profile create 'E:\Profiles\compatibility'
gatekit profile list
gatekit status -p 'E:\Profiles\compatibility'
```

Use a name, permanent profile ID or absolute local path. A new folder requires an existing parent. Attach an existing Manager profile with `gatekit profile attach PATH`. Resolve duplicate names by ID or path.

- After an update, stop the profile and run `gatekit profile refresh equipment` once the build is supported. For another installation, create a profile with `--game PATH`.
- Manager follows Windows or your app language selection. Check the game's language with `gatekit profile language equipment`. After first launch, close BG3 and append a language code to change it. Install the required language archives first.
- Import settings and saves without replacing different files. Use the BG3 data folder for DATA_DIR and a slot folder or its LSV for SLOT_PATH.

```text
gatekit profile import equipment --settings "DATA_DIR" --save "SLOT_PATH"
```

### Storage and isolation

`GATEKIT_HOME` accepts an absolute path for Settings, Profiles, Cache and Temp. Runtime stays beside the executables. The default home is the Manager folder.

The creation result identifies the profile (`root`) and private BG3 data (`player`). Manager, BG3 and profiles can occupy different drives. Each profile has its own home and game view under `AC`. Only verified archive data is shared. Leave the original PAKs intact.

Use only trusted mods. Native code can read and change data accessible to its process and can crash the game. Profile isolation does not prevent access to every external file. In particular, the game may have read access to Steam's local save mirror. See [recovery and isolation](crates/game/player.md).

### Multiplayer

Install the optional GateKit Network Service once from Manager settings
or the CLI. Declining the Windows administrator prompt leaves offline play
available. Stop the game before changing a profile. Both modes default to
off and can be used together. Changes apply on the next launch.

```text
gatekit network-service install
gatekit -p equipment network lan-on
gatekit -p equipment network internet-on
gatekit -p equipment network status
gatekit -p equipment network internet-off
gatekit -p equipment network disable
```

Compare the requested modes with the authorized modes. A new profile
may need its first launch to prepare both renderer images. If verification
fails, BG3 starts offline. Check `gatekit network-service status` and use
`gatekit -p equipment network repair` after restoring the service.
Internet grants outbound access to BG3 and its loaded mods. Lobby access,
invitations and joining a campaign also depend on the game and store.

LAN is off by default. Enabling it grants the game and its loaded mods
private network access. GateKit allows inbound UDP from the local subnet
on private networks for the two BG3 executables in this profile only.
Keep both PCs on a trusted private network. Enable LAN in the host's BG3
session settings and join from the Multiplayer LAN tab. For direct IPv4
connections BG3 defaults to UDP 23253. GateKit prefers this port when
available. Start the host first if several profiles share the machine.
Windows policy and other firewall rules can still prevent connections.
Windows restricts loopback between isolated profiles on one PC.

Before removing the shared service, disable networking in every profile
and check other Manager installations on this PC. Explicit maintenance
with `gatekit network-service repair` or `gatekit network-service remove`
requires administrator approval. Removing Manager files leaves the
service installed.

### Windows Firewall

To explicitly block inbound traffic for both private renderers, install
the network service, disable LAN and launch the profile once. Remove the
block before enabling LAN. Manager removes the profile's rules before a
move or deletion.

```text
gatekit profile firewall equipment setup
gatekit profile firewall equipment status
gatekit profile firewall equipment remove
```

## Projects

Run `gatekit setup` from the Manager folder to check MSVC, Windows SDK and Rust, install missing dependencies through WinGet and rustup, and register this copy. Use `gatekit path status`, `add` or `remove` to manage registration separately. Remove the old entry before moving Manager. `gatekit doctor --json` reports game, development and Tools readiness separately.

For a project containing only data, copy the [native example](sdk/examples/native-project/README.md) to a new directory. Run `gatekit validate gatekit.toml` and `gatekit package --target both`. The standalone PAK and GKM appear in `dist`. A PAK runs with ordinary BG3 when the content supports it. A GKM can also provide GateKit resources, generators and code. See the [field patch](sdk/examples/spell-patch/README.md) for an example.

In an empty directory use `gatekit init` for a native Rust mod. In an existing checkout start with `gatekit build`. Use only trusted projects. Cargo can run build scripts.

```text
gatekit build
gatekit package
gatekit validate dist/Author_MyPlugin-1.0.0.gkm
gatekit run -p Study
```

For an unpublished build, pass `--sdk-archive PATH --sha256 HASH` to `init` using the matching local GateKit-SDK.zip. A project with a release pin can fetch that release through its configured repository. Keep the SDK under `.gatekit` and move it aside before switching versions. An explicit development junction stays in place.

The [SDK guide](sdk/README.md) covers project files. For a deployment-only project use `gatekit init -p Study` and [map files](crates/game/PACKAGES.md#mod-projects). With a build project, run and deploy compile, verify, install and enable the mod in the selected profile. Redeployment requires the same managed version.

Use `gatekit tool tadpole --help`, `gatekit tool candlekeep --help`, `gatekit tool dev --help` or `gatekit tool i18n --help` after installing Tools.

## Launch, capture and automation

GateKit searches parent directories for the nearest `gatekit.toml`. Use `-p NAME` outside a project. Explicitly choosing a different profile skips the discovered project. To deploy to another profile deliberately, pass both `--project PATH` and `-p NAME`.

Each run creates one session. Defaults are DX11, a visible window, the main menu, sound enabled and a skipped intro. Use launch options to override these settings.

```text
gatekit run --renderer vulkan --hidden --mute --save "SLOT_NAME"
gatekit run --continue --timeout 240
gatekit run --level GustavX:Basic_Level_A --gamepad
gatekit run --menu --visible --intro --sound
```

- Use `--hidden` with `show` and `hide` on your desktop. An `--inactive` research desktop cannot become interactive.
- Supply the exact slot folder for a direct save. `--continue` chooses the latest dated save. Use `--menu --visible` for initial prompts or incompatible saves.
- `run --json` reports the confirmed destination in `startup_path`, `level` and `save`. Inspect `intro_skipped`, `loaded` and `errors`. The default 180-second timeout leaves the game under observation. A dialog may prevent normal shutdown.
- See [Screenshots, image sequences and GIFs](crates/game/capture-color.md) for clip settings and color warnings. Check `color.source` in the shot result or per-frame manifest. A private desktop can provide only a limited window preview when no renderer surface is available. The observer keeps two previews up to 960 × 540 for incident reports.

For automation add `--json` and check the exit code. Runtime errors return 1 and argument errors return 2. Read `error` for details. For `doctor` also check `ready` and `missing`. A `muted` value of `null` means GateKit had not detected an audio session when the game became ready.

For a capture tied to a specific launch, replace `SESSION` with the session identifier from `status`. Read `path` from the successful shot result. Stop the test session when finished.

```text
gatekit run -p Research --hidden --level GustavX:Basic_Level_A --json
gatekit status -p Research --json
gatekit shot -p Research --session SESSION --width 960 --json
gatekit stop -p Research --json
```

## Disk usage and updates

```text
gatekit profile usage equipment
gatekit profile retention equipment --sessions 20 --mib 1024
gatekit profile clean equipment
```

At launch and during `clean`, GateKit removes recognized diagnostics from completed sessions beyond the configured limits. The default keeps up to 20 sessions within 1 GiB. `clean NAME --all` removes all such diagnostics. Normal shots in `Captures` count toward this limit. Export important evidence outside the profile with `--output`. Saves, mods and research data are retained.

Close running sessions before an update. A local ZIP works offline. For online checks, set the public GitHub repository in App settings or with `gatekit settings --repository URL`. The manager requires a newer stable SemVer release with a matching ZIP asset and SHA-256. Missing information suppresses the update action. A check never installs a release.

```text
gatekit update --check --json
gatekit update --from .\GateKit-Manager.zip
gatekit tools install --from .\GateKit-Tools.zip
gatekit tools verify --json
gatekit tools remove --confirm
```

An update waits for the running manager to close. Check `Temp/update-result.json` for the replacement result. Modified or unrelated files block replacement. To remove the portable application, preserve your profiles and research data before deleting the extracted files.

## Research and Rust API

```text
gatekit tool tadpole doctor
gatekit tool tadpole processes
gatekit tool candlekeep --db .\research.sqlite init
```

The bundle includes `docs/Tadpole.md`, `docs/Candlekeep.md`, `api.json`, `include/tadpole.h` and licenses. See the source guides for [Tadpole](crates/tadpole/README.md) and [Candlekeep](crates/candlekeep/README.md).

Rust clients can use the same parser and dispatcher as GPUI. Depend on `gatekit-manager` and call `gatekit_manager::execute(vec!["profile".into(), "list".into()])`. The return type is `io::Result<serde_json::Value>`. Pass arguments without the executable name. Use `execute_observed` for progress messages and cancellation. Set `GATEKIT_HOME` and an absolute `GATEKIT_EXE` when embedding in another process. Use `gatekit-game` for lower-level operations.

For GateKit development run `cargo test --locked --workspace --all-targets -- --test-threads=1`. See the [release build instructions](scripts/README.md).
