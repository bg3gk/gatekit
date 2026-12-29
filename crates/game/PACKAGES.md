# Profile content

Replace `Study` after `-p` with a profile name, ID or absolute path. Add `--json` for automation. Close the selected game's session before editing its content. The next launch publishes the selected files in that profile's private game view. Keep the shared BG3 installation unchanged.

| Area | Input | Identity and order |
| --- | --- | --- |
| Mods · BG3 | Local PAK, loose files, third-party loader | Module UUID or managed import ID |
| Mods · GateKit | GKM, assembled loose package, public GitHub release | Package ID |
| Saves | BG3 save slot or LSV | Exact slot directory, campaign ID |

Only enable native code from sources you trust. A DLL runs in the game process and can crash it. File digests detect changes during import and deployment. They cannot establish authorship.

## One queue per profile

Open **Mods** and clear the search and filters. Drag a row or select it and press Alt+Up or Alt+Down. Escape cancels a drag. The queue includes disabled mods so that a checkbox preserves the mod's position. Filters retain the original numbers. Loaders without positional resources appear separately. Use a checkbox to enable a mod or select several rows for bulk actions.

```text
gatekit -p Study --json content list --locale ru
gatekit -p Study content order --expected bg3:49f3fa90-6f58-4091-9a1b-80df6ecbad01,gatekit:example/wardrobe gatekit:example/wardrobe bg3:49f3fa90-6f58-4091-9a1b-80df6ecbad01
```

Read `priorities` before each move. Pass the complete old array to `--expected` and the complete new permutation as positional arguments. Use a JSON array for `--expected` if an import ID contains a comma. A stale view, missing ID or repeated ID aborts the move. Prefixes distinguish a BG3 module (`bg3:`), a GateKit package (`gatekit:`) and a managed import without module metadata (`import:`). Take identifiers directly from the listing. Display names can change with the language.

## Ordinary BG3 mods

Each module of a multi-module PAK has its own row. Use the module actions to switch individual modules, or the bundle actions in its details to switch the entire import. Removal always covers the whole import. The confirmation lists the affected files and modules.

The manager looks for local artwork beside the module's `meta.lsx` in a PAK or under `Data/Mods/<folder>` in an imported folder. It considers `banner`, `art/banner`, `thumbnail` and `preview` with WebP, PNG, JPG or JPEG extensions. For a packed module it can also use `ScriptExtender/Lua/ui/<module name>.png`. Missing or unreadable pictures leave the row undecorated. Thumbnails are decoded on demand and kept in memory for the selected profile.

Import a PAK directly, a single loader DLL for `bin/`, or a folder or ZIP containing `Mods/*.pak`, `Data/...` and `bin/...` files. ZIPs may also contain PAKs at the top level. The name of the selected file or directory identifies the entire bundle. Imports start disabled. Ordinary mods work with the GateKit runtime switched off.

```text
gatekit -p Study mods install Dice.pak
gatekit -p Study mods install Wardrobe.pak
gatekit -p Study mods enable Dice.pak Wardrobe.pak
gatekit -p Study --json mods list
gatekit -p Study --json mods deployed
gatekit -p Study mods disable Wardrobe.pak
gatekit -p Study mods remove Wardrobe.pak
gatekit -p Study mods remove Wardrobe.pak --confirm
```

The `order` array in `mods list` contains selected BG3 modules without the base campaign. GateKit projects this subset of the queue into `modsettings.lsx`. Check each bundle's `issues` for missing dependencies, duplicate IDs, conflicts and incomplete metadata before launch. A native override can affect game assets even without an entry in the module list.

With the profile stopped, `mods deployed` hashes each PAK in the private Mods folder and reads the order in each player's actual `modsettings.lsx`. A null `settings` means that the file is missing. A PAK can be present without being selected. Use `saves modules` to check what a particular save records.

Use a module UUID to toggle one module inside a multi-module PAK. Qualify it with the bundle name as `Wardrobe.pak/UUID` if another import has the same module. Selecting the bundle enables all its modules. Loose files in that bundle remain deployed while it is enabled. The removal command without `--confirm` previews the affected imports. A PAK copied manually to the private BG3 Mods directory remains yours to remove. Import a manual override through the manager to make it reversible.

GateKit stores imported sources and selection metadata in `GateKit/BG3Mods` under the profile. Keep these copies intact. Changing the selection affects the next deployment. Removing a bundle from the library retires its unchanged deployed files at that point.

If BG3 resets the module list, open **Mods** and review the reported issues. Disable incomplete PAKs containing only metadata. Finish the game's own setup and review its mod policy in the in-game Mod Manager. Check the Installed tab for missing requirements or incompatible mods. GateKit keeps the selected order for the next launch. In JSON, `observed_order` shows a changed order read from disk when available. For a new profile you may explicitly import your own existing BG3 settings before its first launch with `gatekit profile import Study --settings "BG3 data directory"`. GateKit never makes policy choices for you.

## Mod projects

The author file is `gatekit.toml`. Declare the package once under `[package]`.
A pure data project needs no Rust workspace. Run the following commands from a native
BG3 data project. Choose fresh directories for imported or unpacked projects.

~~~text
gatekit validate gatekit.toml
gatekit package --target both
gatekit import-pak Source.pak Imported --id example/wardrobe
gatekit unpack dist/Example_Wardrobe-1.2.0.gkm Editable
gatekit --project Editable/gatekit.toml package
~~~

The default target is GKM. Set `targets = ["pak", "gkm"]` in `[content]` or use
`--target pak`, `--target gkm` or `--target both`. Native paths below `Data/BG3`
and module UUIDs are identical across outputs. Generating meta.lsx from a
template preserves unknown extensions and verifies the original UUID and folder.
Import keeps the original PAK as `package/content.pak`. Direct projection requires
a single-part, non-solid v18 package. Keep unsupported archives intact.

Match the complete native path when replacing a game file. Both exports
use LSPK priority 100 for these direct replacements, retaining a higher
priority from an imported archive.

| Path | Files |
| --- | --- |
| `Generated/Public/` | DDS textures and GR2 models |
| `Public/<module>/Assets/Characters/` | GR2 skeletons |
| `Public/<module>/Assets/Materials/` | LSF and BSHD material data |
| `Public/<module>/Assets/Sound/` | BNK sound banks and WEM audio |
| `Public/<module>/ClassDescriptions/` | `ClassDescriptions.lsx` |
| `Public/<module>/Progressions/` | `Progressions.lsx` |
| `Public/<module>/Lists/` | `SpellLists.lsx` |
| `Public/<module>/Timeline/Generated/` | `*_Default.lsf` timelines directly in that folder |
| `Mods/<module>/Story/Dialogs/` | LSJ dialogues |
| `Mods/<module>/Story/DialogsBinary/` | LSF dialogues |

Priority applies to the whole archive. An intact standalone import retains
its own header. Direct Bink playback requires uncompressed bytes and flag 2.
Verify playback separately from file selection.

When selected archives compete for one of these paths or a `Video/*.bk2`
file, GateKit copies just the winning ranges to `Mods/GateKitDirect.pak`
in the private game view. The last provider in content order wins.
The generated PAK uses priority 255 and retires when the conflict clears.
See `resources list` or `resources catalog --path PATH` for the
participants, winner and any diagnostic under `direct`. Use matching path
spelling and nonempty, uncompressed members in single-volume, non-solid
v18 archives. Duplicate providers, loose conflicts or an existing priority
of 255 prevent this projection. Different paths with a shared resource
key follow the rules of the corresponding game system.

Unpack reconstructs a project with exact binary assets, operations and available
schemas. Comments, Rust source and editable originals of compiled assets are
outside that format. Use `gatekit --project Editable/gatekit.toml -p Study run` to test the rebuilt project.
Keep the delivered entry in `package/` when no Rust sources are available.
For a project from scratch, run `gatekit init --data --id example/wardrobe`
in an empty directory. Use `validate` or `package` with `--schema OWNER` to
check external fields against the owner's project file or package. See
**Edit a distributed package** in the [SDK guide](../../sdk/README.md).

Standalone export rejects missing native content and required GateKit features.
An author may list only independently optional capabilities in
`content.pak_optional`. Supported names are `runtime`, `resources`, `prepare`,
`deployment` and `dependencies`. Review `omitted` before distributing either
variant. Choose one provider if alternatives share module IDs. Check the saved
module versions, GateKit requirements and stored state before switching.

For a native Cargo project use `gatekit init` without a profile. See the [SDK guide](../../sdk/README.md) for the build table. `gatekit deploy -p Study` and `gatekit run -p Study` install and enable the verified build through the package library. Use mapped ZIP files for loose resources.

Run `gatekit -p Study init` in a project folder. Edit the new `gatekit.toml` to map existing build outputs. Source paths are relative to this file. Use `--project PATH` to name a project explicitly. Automatic lookup searches the current directory and its parents.

```toml
profile = "Study"
renderer = "dx11"
hidden = true

[[files]]
source = "dist/Example.pak"

[[files]]
source = "dist/modsettings.lsx"

[[files]]
source = "assets/Public"
target = "Data/Public"

[[files]]
source = "dist/Example.dll"
target = "bin/NativeMods/Example.dll"
```

Use only the mappings you need. A loose native mod needs its corresponding loader. A ZIP uses the same destinations as ordinary mods and can include one `modsettings.lsx`. A helper executable mapped into the private bin remains a file until you launch it. Game executables, store libraries, GateKit runtime names and stock replacements are reserved. Use a loader bundle for the supported Bink replacement.

`gatekit deploy` synchronizes the project without starting BG3. `gatekit run` synchronizes it before launch. Remove unwanted mappings and deploy again to retire their outputs. The next launch without that project also retires its outputs. Project mappings, active GateKit packages and ordinary mods share one deployment transaction. Each target needs a single source. One explicit module settings mapping can supply the initial order. GateKit folds the profile's ordinary module selections into it, preserving the base campaign and backing up existing settings before replacement. A manually changed output blocks replacement until you reconcile it.

## Saves and campaigns

```text
gatekit -p Study --json saves list
gatekit -p Study --json saves latest
gatekit -p Study --json saves modules "Slot"
gatekit -p Study saves import "Transfer/Slot"
gatekit -p Study saves preview "Slot" --output "preview.png"
gatekit -p Study saves export "Slot" --output "Backups"
gatekit -p Study saves copy "Slot" --to "Second profile"
gatekit -p Study saves open "Slot"
gatekit -p Study run --save "Slot"
gatekit -p Study run --continue
```

Replace `Slot` with the exact `slot` from the list, including any character prefix. The displayed save name may be shorter. Rows include available party members, class, level, difficulty, location, UTC date, elapsed time, type, bytes, preview availability and required modules. Campaign grouping uses the saved `GameSessionID`. Branches with the same ID stay together. Manager separates unreadable saves and saves with an unknown campaign. Search temporarily expands matching groups.

Play time uses the latest dated save's campaign clock and excludes its initial offset. `saves latest` reads archive metadata and skips the mod inventory. Manager's Continue button passes the displayed slot explicitly. The module list comes from the save itself. Interface changes, loose files and external loaders can be absent from this list.

With the profile stopped, `saves modules` opens the single LSV in that exact slot, reads `meta.lsf` and hashes the complete archive through the same open file. The result gives the path relative to `PlayerProfiles`, SHA-256 and the ordered `ModuleShortDesc` rows under `MetaData/MetaData/ModuleSettings/Mods`. Each row includes the UUID, folder, name and a decimal `version64` string. Keep that string intact when comparing versions. Reusing a quicksave slot can change the digest and its requirements.

An empty table gives `modules: []`. Missing settings, ambiguous rows and incomplete metadata fail the explicit inspection. The save browser retains available details and reports `modules: null` with an issue when the dependencies are unknown.

During play, Manager can inspect completed slots without acquiring a launch lease or recovering file transactions. It checks the identity, size and write time of both the archive and its preview before publishing a result. The running game can replace a quicksave during a read. An in-progress replacement can delay the update until the next file or save completion event. While running, module status `required` describes a saved dependency. The stopped profile's full list distinguishes missing, disabled and different installed versions.

Import accepts a directory or its LSV. Export creates a new slot directory under the requested output directory. Transfers preserve the LSV and matching sidecar files. Stop the game before changing files or using the CLI's `saves preview` command to write a PNG. Without an output path the profile retains up to 16 generated thumbnails. Manager keeps its own bounded image cache in memory.

Run `gatekit -p Study --json saves delete "Slot" "Other slot"` or `gatekit -p Study --json saves delete --campaign UUID`. Check the exact slots and total bytes, then repeat the same command with `--confirm TOKEN` using the returned token. A changed selection or file invalidates the token. **Deletion is permanent.** Export anything you need first.

### Inspect saved GateKit state

~~~text
gatekit -p Study --json saves inspect "Slot"
gatekit -p Study --json saves storage profile
gatekit -p Study --json saves storage campaign --slot "Slot"
gatekit -p Study --json saves storage save --slot "Slot"
gatekit -p Study --json saves restore "Slot"
~~~

Profile data stays in the selected profile. Campaign data follows the verified
GameSessionID within that profile. Save data follows the exact LSV revision.
Review the restore preview before adding `--apply --revision SHA256`. Preserve
a backup or use a new profile. An incomplete snapshot cannot identify every
provider or guarantee that the installed versions can load the saved world.

### Party portraits

The preview uses the selected save's active party. Desktop uses [offline reconstruction](#offline-reconstruction) for the preview and campaign headers. When reconstruction fails, the saved icon reader can fill gaps at the original active party positions. It never assigns the host by position. A portrait with uncertain ownership or missing data is omitted. No game assets are distributed, and no running game or Script Extender is required.

#### Saved icon reader

A companion sent back to camp can still have a portrait in the save. Manager checks active membership before displaying it. When Shadowheart left a four-member group, the save still contained all four generated images, with hers first. Only the three remaining party members appeared in the preview. She returned in the fourth position with her original portrait and no disguise.

`SaveInfo.json` provides the active roster. Its matching `CharacterIconID` values in `meta.lsf` distinguish two cases.

- `CustomIconSet` identifies an image created by BG3. Manager extracts the character's own WebP from `Globals.lsf`. This applies to companions as well as the main character.
- An explicit icon name can supersede the embedded image. Manager looks up that exact DDS basename in deployed profile PAKs and the verified local `Gustav_Textures.pak` and `Shared.pak`. In a four-member campaign, Shadowheart's displayed portrait changed from a Drow disguise to her own image and then a Dragonborn disguise. The embedded WebP stayed byte-for-byte identical through these changes.

Summons can appear in the active roster without a matching `CharacterIconID`. For these saves, Manager resolves the player entries in their original order and checks them against the icon names attached to each entity. A creature's sole icon can be matched by its full resource name. The tested raven familiar shared its UUID with a different raven portrait. Manager places the familiar beside its summoner when the save confirms the relationship in both directions.

The [NewAge component data](https://github.com/DanFinchUK/bg3-savefile-parser/blob/master/FORMAT.md#embedded-character-portraits--decoded-2026-06-11) uses offsets relative to the body after the 48-byte LSMF header. Body offsets 8 and 16 delimit the entity GUIDs, 24 and 32 the component ownership table. Manager resolves the ordered GUIDs in `CompositionComponent` through reciprocal links in `MemberComponent`. The same save-local owner indices select `AvatarComponent` and `CharacterCreationCustomIconComponent` rows. Image order alone can confuse companions or return the Dream Guardian. Stable GUIDs permit comparisons across saves even when the owner indices change.

[Candlekeep's portrait checks](../candlekeep/examples/portraits.rs) verify the schema references, client version check and texture paths in both Windows renderers. During a DX11 load all four WebP hashes entering the client icon decoder matched the saved images. A decoder hit alone does not establish the visible portrait. The optional [HUD comparison](src/content/portraits/hud.rs) checks the output against captured pixels.

[Larian's Patch 5 notes](https://baldursgate3.game/news/patch-5-now-live_99) confirm an armour update for Oathbreakers after levelling up. In a DX11 level-up from 2 to 3, both the Dark Urge and Shadowheart received new portraits. The next completed save contained exact copies of the new WebPs seen by the game's decoder. Shadowheart's active Dragonborn disguise still selected its own named icon.

The Magic Mirror refreshed the Dark Urge's portrait. A subsequent [class change](https://docs.baldursgate3.game/index.php?title=RequestRespec) with Withers from level 3 Fighter to level 1 Barbarian refreshed it again. In both cases, the new WebP observed in memory during editing matched the one in the client decoder after confirmation and in the next completed save. Earlier slots retain their original images. Manager reads each slot independently and rechecks portraits that use named textures when the local PAKs or active mod configuration change.

For a reproducible comparison, build the [Tadpole example](../tadpole/examples/portrait_trace.rs) with `cargo build --locked --release -p gatekit-tadpole --example portrait_trace`. Run `portrait_trace snapshot <profile-directory>` after each completed save or `portrait_trace snapshot <copy.lsv>` for a saved copy. Redirect the two JSON records to separate files and run `portrait_trace diff before.json after.json`. Adding the running profile's PID to the directory command enables a bounded, read-only search for 300×300 VP8 buffers. Only candidate hashes and counts are retained. Memory can include stale data, and the search can end before all regions are read. The separate `version`, `icon` and `portrait` modes use Tadpole execution breakpoints in a test process. Only positive observations with clean detach and restored registers are evidence.

#### Offline reconstruction

Desktop reconstructs the active party from a completed LSV using the [Rust library](src/portraits/mod.rs). The save screenshot stays separate. Campaign headers use the confirmed host of the latest revision. Desktop stores transparent AVIF layers, party receipts and digests of unchanged mod archive parts under `GateKit/Portraits` in the selected profile. Digest reuse requires matching file identity and journal records. Without those records Manager hashes the file again.

Enable the `portraits` feature of `gatekit-game` and follow the [build prerequisites](../../scripts/README.md#build-manager-and-the-sdk). Run `gatekit_game::portraits::Portraits::open` on a background worker with the selected profile root, verified installation Data directory and enabled profile PAK paths in increasing override priority. Keep this view for one profile and installation. Apply `update` when the list changes. Drop the view before replacing a pinned archive in place and reopen it afterwards.

Call `generate` with the profile's LSV path. Check the returned profile, archive revision and resource identity against the current selection before display. The view rechecks the archive digest on every call. It keeps the last complete result and up to 16 recently used individual layers for this profile. Each new revision supplies the roster, owner numbers, host and background. Matching appearances can reuse a layer after checking its resource dependencies. Use `clear()` to release both caches. A member GUID identifies the actor. Owner numbers are local to this save. Use `avatar()` only when available. An ambiguous leader or missing host layer leaves the header empty.

Individual layers are 256 × 256 with straight alpha. The 720 × 204 group aligns the projected midpoint of the eyes at row 99. Tall hair and horns fade at the upper edge. Equipment uses the active visual slot table and mesh vertex masks to hide covered body regions. Exposed seams still depend on the fit of the original meshes.

The result includes the original preview when readable, transparent PNGs, a group layer without summons or helmets and an optional composite. Check individual diagnostics and show resource mismatches from `unmatched_modules`. Missing direct references can prevent one portrait from rendering. A missing override of an existing resource can also change appearance without leaving a broken reference. Shading, temporary forms and mod coverage remain approximate.

## GateKit packages

Use **Mods → Install** or `packages install` to keep a managed GKM in the selected profile's private BG3 `Mods` directory. Manager preserves the archive bytes. A GKM placed there manually is discovered by ID and stays under your control. A new GKM is selected unless that ID was explicitly disabled. A rename leaves selection and order unchanged. A duplicate ID requires choosing a provider. An assembled development folder uses `GateKitMods` and requires explicit enablement. Inspect blocked dependencies before launch. Vanilla keeps GateKit packages inactive.

```text
gatekit -p Study packages install Example_Wardrobe-1.2.0.gkm
gatekit -p Study packages enable example/palette example/wardrobe
gatekit -p Study --json packages list
gatekit -p Study --json packages operations
gatekit -p Study --json packages operations example/wardrobe/palette.select
gatekit -p Study packages source example/wardrobe https://github.com/OWNER/REPOSITORY
gatekit -p Study --json packages update example/wardrobe --check
gatekit -p Study packages update example/wardrobe --from Example_Wardrobe-1.3.0.gkm
gatekit -p Study packages disable example/wardrobe
gatekit -p Study packages remove example/wardrobe --confirm
```

`packages install` also accepts a local directory or public GitHub repository URL. A repository install needs a stable GitHub release with one GKM, a SHA-256 digest, size and matching package version. A profile override set by `packages source` takes precedence over `repository`. Pass an empty URL to clear it. Online updates look for a newer stable semantic version with one matching asset, such as `Example_Wardrobe-1.3.0.gkm` or `Example_Wardrobe.gkm`. Use `--check` for a report. Local updates work offline.

### Checking compatibility

In **Mods**, select a GateKit package to see the operations it provides, its dependencies and the packages that use it. Choose **Check compatibility without installing** in the package installer or the GKM update form. After an online check finds a release, **Preview compatibility** downloads and inspects that release without replacing the installed files. These checks work with Manager alone.

```text
gatekit -p Study --json packages install Example_Wardrobe-1.2.0.gkm --preview
gatekit -p Study --json packages enable example/palette example/wardrobe --preview
gatekit -p Study --json packages update example/wardrobe --from Example_Wardrobe-1.3.0.gkm --preview
gatekit -p Study --json packages dependents example/palette
gatekit -p Study --json packages operations example/wardrobe/palette.select
```

The preview assumes the candidate would be enabled. After installation, check `enabled` in `packages list --json` against the [selection rules for archives and folders](#gatekit-packages). Inspect `requires` and `required_by` for direct dependencies. A missing operation and an incompatible generation have distinct status codes. Check the requested generation against `provided`, then choose a compatible provider or update the consumer. An update to a selected package stops before replacing files if it would break that package or make another active package ineligible.

Use **Preview enabling** or `packages enable --preview` for installed GateKit packages. Manager adds all requested IDs to the current selection in memory and resolves the combined graph without executing package code. A group report lists individual packages under `members`. Check `problems` for blocked requirements and conflicts. The `inactive` and `restored` lists describe changes to the other mods. The `optional` and `optional_restored` lists describe lost and recovered features of consumers that stay eligible. Compatibility assumes the runtime is enabled. If `runtime_enabled` is false, turn on GateKit in the profile before launching. Preview leaves files and selections untouched. Run the command without `--preview` to enable the packages.

`packages dependents ID` also shows the impact of disabling or removing a package. Required losses cascade through dependent packages. Optional losses affect only the listed features. Other packages keep their selection. Reinstalling a removed provider and enabling a compatible version restores eligible consumers automatically. Review the next selection with `packages list`.

Each row's `active` describes eligibility for the next launch. The separate `last_activation` in `packages list` and `content list` reports the last Host startup response for this workspace. Inspect `approved`, `diagnostic` and `errors` for startup failures. Only a matching running session, renderer image, game build and ordered package hashes can set `last_activation.active`. **Launch once** can use a different renderer while its session and plan are verified. After exit, the report is historical and Manager compares its image against the saved renderer again. A successful startup does not verify later hot reloads or in-game effects.

### Replacing a local development build

Stop the game for this profile. Rebuild the package in a separate folder or GKM. For a managed installation with the same ID and exact version, choose **Replace the same version with a local build** in the GKM update form or run the commands below.

```text
gatekit -p Study --json packages redeploy example/wardrobe --from Example_Wardrobe-1.2.0.gkm --preview
gatekit -p Study packages redeploy example/wardrobe --from Example_Wardrobe-1.2.0.gkm
gatekit -p Study --json packages list
```

`redeploy` accepts a local folder or GKM and never checks a release server. It verifies the existing installation receipt and both package hashes. A selected package must pass the usual dependency checks. The package transaction replaces the managed installation and retains the selection, priority and update source. Check `sha256` against the preview before the next launch. A manually modified installation must be reconciled first.

Use `packages update` for a newer version. In a project without a package declaration, `gatekit deploy` synchronizes mappings and selected resources without changing installed package sources.

## Identity and delivery

Use `publisher/package-name` everywhere a package is referenced. Keep the complete ID within 128 ASCII bytes. Each segment starts with a lowercase letter, followed by lowercase letters or digits, with single hyphens only between words. Windows device names are forbidden. The version, title, author label, locale and folder never determine the ID. A fork needs its own ID. Claiming a publisher name supplies no proof of ownership.

Capitalize words in each segment, concatenate them and join the two segments with an underscore. Use the result for the folder and DLL stem. Acronyms may retain their preferred case. For example, distribute `example/wardrobe` as `Example_Wardrobe-1.2.0.gkm` with this layout.

```text
Example_Wardrobe-1.2.0.gkm
  manifest.toml
  index.cbor
  Example_Wardrobe.dll
  icon.webp
  banner.webp
  Resources/
  Defaults/
```

Include only applicable resources. Use a `.wasm` file for a Rust guest and no entry for data. Safe alternate names produce advisory diagnostics. If two IDs suggest the same name, choose distinct safe folders and DLL names and update each manifest entry accordingly. Import keeps the supplied folder, including any safe rename. Updates retain the managed destination. GateKit never infers an ID from a directory or searches for an alternate copy.

## Package declaration

Edit the following tables in `gatekit.toml`. The packager generates the delivery `manifest.toml` at the GKM root. Put assets such as icon.webp inside `package/`.

For a project that tracks the [reference Steam build](../../sdk/rust/reference.rs), `builds = "reference"` in `[package]` resolves to Manager's reference ID during packaging. Shipped SDK examples and GKM manifests contain the numeric list. Keep a fixed list in your project if the package targets specific images across Manager updates.

```toml
[package]
id = "example/wardrobe"
title = "Wardrobe"
author = "Example"
version = "1.2.0"
description = "Adds wardrobe rules for companions."
api = 2
side = "client"
entry = "Example_Wardrobe.dll"
icon = "icon.webp"
banner = "banner.webp"
conflicts = ["example/older-wardrobe"]
load_before = ["example/portraits"]
load_after = ["example/lighting"]

[package.dependencies]
"example/palette" = ">=1.0.0, <2.0.0"

[package.resources]
palettes = "Resources"
defaults = "Defaults/wardrobe.toml"
```

| Field | Meaning |
| --- | --- |
| `id` | Permanent package ID as defined above. |
| `title`, `author`, `description` | Nonempty text. Title and author each allow 256 UTF-8 bytes. Description allows 16 KiB and line breaks. |
| `version` | Semantic version, up to 128 bytes. |
| `repository` | Optional public GitHub repository URL used for package updates. |
| `api` | Required GateKit API generation. The current value is 2. |
| `builds` | Supported numeric game build IDs. An explicit nonempty list restricts activation to those builds. Engine providers, deployment packages and the `effects` and `changes` resources require a nonempty list. Consumers relying only on stable operations can omit it. |
| `engine_provider` | Set to true for a native plugin registering physical engine bindings. Providers of equipment visibility, receipts, withdrawals or shared UI observations must set this flag and list the supported builds. Importing an operation alone does not require it. Defaults to false. |
| `side` | Declared role, either `client` or `host`. Host packages and their dependents remain disabled until GateKit can confirm that the local player is the game host. |
| `entry` | Optional. One AMD64 DLL exporting `GateKitPluginInit` or a standalone Wasm module. Omit it for a data-only package. |
| `icon`, `banner` | Optional WebP files. Use a square logo for the package row and a wide banner for details. Each must decode within 4096 × 4096 pixels, 8 MiB encoded and a 64 MiB decoder allocation limit. |
| `conflicts` | Optional array of other package IDs. A one-sided declaration blocks both selected packages. |
| `load_before`, `load_after` | Optional arrays of other full IDs. These hints only apply to active peers and never enable a package. |
| `dependencies` | Optional table of package IDs and Cargo-style SemVer ranges. Quote IDs. Each dependency must be selected separately. |
| `contracts` | Operation imports and exports. Generated declarations are discovered automatically. |
| `resources` | Named files or directories relative to the root. Keys begin with a lowercase ASCII letter and allow lowercase letters, digits, hyphens and underscores. |
| `generators` | Named Prepare generators with a `wasm` member, `reads` and `writes`. Each key names a resource type and record. |
| `resources.locale_formatters` | Optional private Wasm module for `resources.locales`. Keep it separate from `entry` and deployment mappings. Its callbacks must match the formatter IDs used across all supplied languages. |

A data-only package must supply at least one named resource, deployment, generator, operation, schema, game file or preserved PAK.

Use forward slashes in relative paths and match the actual case exactly. Reject absolute paths, empty components, traversal, streams, Windows device names, case collisions, links and nested manifests. Do not include game executables or store libraries. Declare loader targets explicitly. Additional private DLLs may accompany a native entry. Discovery never treats them as plugins. Use unique DLL basenames across active packages because the process shares a loader. Resource declarations identify content for consumers. A consumer still has to register game resources.

### Operation dependencies

Use a package-qualified name and a positive contract generation. For example, a package that dynamically selects a placement operation can add this declaration to `gatekit.toml`.

```toml
[[package.contracts.imports]]
operation = "example/wardrobe/palette.select"
generation = 1
feature = "Select a colour scheme"
optional = true
```

Native Rust and Wasm entries can all import operations. The SDK embeds native references in the DLL's read-only `.gkops` section. Manager reads these bytes without loading the DLL. Inspection also reads typed Wasm callback names. Declare computed imports explicitly. Required uses take precedence over optional references to the same generation.

Use the [SDK examples](../../sdk/README.md) to generate export metadata.
Native entries can provide batches with `client.provide` and publish InAPI
extensions. An explicit native declaration uses `[[package.contracts.exports]]`
with `operation` and `generation`. A Wasm InAPI provider uses `wasm_provider!`
to embed its exports and optional outgoing references in the module's
`.gkops` custom section. For a watch, include both the event and its
linked query. Check the links with `packages operations gatekit/reputation/written`
and `packages operations gatekit/reputation/score` for the
[Lookout example](../../sdk/examples/lookout/lib.rs).
A `wasm_transform!` callback declares its required
operation in its export name. These package dependencies use no WebAssembly
imports. Use a `.wasm` entry and the ordinary Cargo `[build]` settings. The package reader checks
the dispatch signature and declarations. Host checks the full operation
schemas before activation. Providing `gatekit/equipment.visibility` requires
a native engine provider for the selected build. The Host resolver alone
supplies no game observations. Keep the operation generation independent
of package versions and the save schema.

Manager reports the importing package, feature, requested generation, provider, status and source location where known. A required operation imposes initialization order and propagates a missing provider or incompatible generation to dependents. An unavailable optional operation leaves the package eligible. Review `packages operations` before changing a provider. An available contract alone cannot confirm a live game observation.

## Profile deployment

A package without an `entry` can map destinations to files inside the package. Use only the mappings that belong to that package. For example, the following table adds a loader, a game mod and a loose resource.

```toml
[package.deploy]
"bin/DWrite.dll" = "Loader/DWrite.dll"
"Mods/Example.pak" = "Archives/Example.pak"
"Data/Public/Example/Stats/Generated/Data/Items.txt" = "Resources/Items.txt"
```

A mapping for `modsettings.lsx` targets the game's Public profile. A deployed DLL must be a verified AMD64 DLL. The sole supported stock replacement is `"bin/bink2w64.dll" = "Loader/bink2w64.dll"`. GateKit reserves `bin/bink2w64_original.dll` for restoration. A conflicting destination or a modified original stops deployment.

## Validation and ordering

Run the SDK's `gatekit-validate.exe <folder-or-gkm>` before distributing a package. A successful check prints the manifest, path and lowercase SHA-256. Validation reads the package without running it. It checks a native entry's architecture, DLL flags and unique executable, non-forwarded export. Wasm modules must validate, declare the required memory and callbacks, and have no imports or start function. Launch separately checks platform compatibility and dependency selection.

For an assembled loose package, use `gatekit-validate.exe --pack <folder> <new-archive.gkm>`. For a project, use `gatekit package`. A GKM has ZIP or ZIP64 members at its root. A native projection additionally exposes the BG3 v18 table over verified stored ranges. Keep service members outside game paths. The package build digest covers the delivery manifest and indexed content. Use the file SHA-256 separately to verify a distribution download. The manifest limit is 64 KiB. A native game row retains its 32-bit size and 48-bit offset limits even with ZIP64.

The catalog groups packages by ID. Duplicate IDs, unmet requirements, dependency cycles, incompatible builds, explicit conflicts and colliding DLL names receive a reason. Blocked dependencies also disable their dependents. Independent packages remain available.

Required dependencies initialize first. Compatible author hints refine this order. The profile breaks ties between ready packages, with the package ID as a deterministic fallback. A hint that contradicts explicitly ranked peers is ignored. Initialization and event delivery follow this technical order. Shutdown reverses it. Resource changes always follow the content queue.

The profile keeps the content queue in `GateKit/BG3Mods/selection.json`. GateKit package activation and installation receipts belong to `GateKit/Player/packages.json`. Keep mutable settings and user data outside package folders. The manager reserves `GateKitMods/.gatekit` for its own transactions.

## Inspect game and mod resources

Run these commands against a modded profile. The last example reads the
first 32 decoded bytes of a stock Stats file or its final replacement.

```text
gatekit -p Study --json resources catalog --conflicts --limit 20
gatekit -p Study --json resources catalog --records --kind bank --path /Content/Assets/
gatekit -p Study --json resources catalog --kind stats --key Target_SacredFlame
gatekit -p Study --json resources catalog --path Public/Shared/Stats/Generated/Data/Spell_Target.txt --offset 0 --length 32
```

The catalog reads installed game archives, selected PAK and GKM projections
and loose Data files without executing mod code. The queue identifies each
physical source. A source or member number belongs to one retained generation.
Use a virtual path for file lookup and a scoped native key for records.
The default path filter matches part of the path. A range requires an exact
path and a single final candidate. The maximum response is 65,536 bytes.
Direct files support partial reads. Compressed files may require decoding
a block or a whole solid archive.

`--records` decodes supported metadata. Use `--kind` and `--path` to narrow
large scans. Physical kinds with record readers include `bank`, `class`,
`dialog`, `localization`, `loot`, `progression`, `spell-list`, `stats`,
`template`, `timeline` and `ui`. Use `--kind operation --records` for
package operations alone. `--conflicts` finds repeated paths or scoped keys.
Inspect all contributions before treating a repetition as a conflict. For
field resolution use `resources explain`. A physical winner does not establish
that BG3 accepted it or refreshed a live instance. Files with unsupported
metadata remain available by path. Check `unreadable`, `reasons` and
`diagnostics` before relying on record counts.

`mods list` reports installed game manifests that supply declared dependencies
under `installed_game_dependencies`. The game determines DLC access and
active rulesets.

## Inspect resource decisions

~~~text
gatekit -p Study --json resources list --package example/pulse
gatekit -p Study --json resources explain gatekit/bg3/spell Target_ExamplePulse --field TargetRadius
~~~

Use the reported revision, contributing package ID and operation ordinal in
`resources choose SCHEMA ID PACKAGE ORDINAL --field FIELD --revision REVISION`.
Use `resources clear SCHEMA ID --field FIELD --revision REVISION` to restore
queue order. Repeat `--field` for nested paths. An ordinal is local to that
build. A decision applies after a rebuild only when the field semantics and
participants still match uniquely.

The Stats adapter compares type and record name across virtual paths. A
self-referential `using` reads the previous definition. Other parents feed
their descendants after field selection. Explicit empty values remain distinct
from omissions. The adapter edits supported SpellData fields and existing
SpellList attributes in their winning source files. It retains other lines
and XML attributes. Duplicate definitions and incomplete ancestry can prevent
a reliable choice. A projected file proves delivery only. Restart the game
to check Stats changes in the consumer.

## Translations and resource changes

Add `locales = "Locales"` or `changes = "Changes.toml"` under `[package.resources]`. A translation-only package can omit `entry`. Use literal `mod.title` and `mod.description` in the English catalog to supply package metadata. A mod can supply only overrides for other owners if it supplies its own metadata in the manifest. See the localization guide for named arguments, language fallback, static inspection, game handles and standalone XML or LOCA export.

Run `gatekit package` in each SDK project `examples/resources` and `examples/overrides`, install the resulting GKMs, enable `gatekit/arcana` and `gatekit/frost` and place Frost last. Inspect the changes with `content list --locale ru`. Each `[[change]]` names its target, kind, operation and value. The last three edits in `examples/overrides/package/Changes.toml` address native records on the reference Steam build.

```toml
[[change]]
target = "SpellData/Projectile_MagicMissile"
kind = "record"
operation = "Set"
field = "TargetRadius"
value = 21

[[change]]
target = "SpellList/0e33c4d4-d784-4cfb-852e-e510dd100ef2"
kind = "list"
operation = "Remove"
value = "Projectile_MagicMissile"

[[change]]
target = "Progression/92744093-a9b4-4df1-9e84-9d0b1dfea91d"
kind = "record"
operation = "Set"
field = "SelectSpells[2].Count"
value = 7
```

| Target | Accepted changes |
| --- | --- |
| JSON configuration or record under `Data/Public/` | `Replace` defines the object. `Set` and `Merge` preserve the types of declared fields. |
| JSON list under `Data/Public/` or `SpellList/<uuid>` | `Replace`, `Add`, `Remove`, `Append`, `InsertBefore`, `InsertAfter`. Insertions require a unique `anchor`. |
| `SpellData/<name>` | `Set` and `Merge` against a known, unambiguous stock record. |
| `Progression/<uuid>` | `Set` and `Merge` on existing `SelectSpells` and `AddSpells` arguments of a unique class progression. |
| Texture or icon, GR2 model, WEM or BNK sound | `Replace` using a matching package file. The destination is a loose file under `Data/Public/`. |

JSON output needs a consumer that understands the schema. Native stats use the corresponding game data files. A successful preview describes the prepared data. The engine can still reject or supersede a file. Ordinary PAK records retain BG3's native behavior. Unknown formats have no implicit merge operation.

### Native records

The first edit changes the base Magic Missile `TargetRadius` from 18 to 21. `SpellData` accepts existing numeric fields only. `TargetRadius` and `AreaRadius` allow finite values from 0 to 150, `Level` allows integers from 0 to 9, and `ProjectileCount` and `AmountOfTargets` allow integers from 1 to 64. Inherited fields without a literal in this entry are unavailable.

The second edit removes `Projectile_MagicMissile` from the Eldritch Knight spell scroll list. The stock `EldritchKnight` class description points to this specific list, which goes from 58 entries to 57. List values use internal spell names. `Add` skips existing names, `Append` permits repetition and `Remove` removes every matching entry.

The third edit changes the level 1 Wizard multiclass progression. Its first `SelectSpells` chooses three cantrips. Its second chooses six level 1 spells, which the example increases to seven. Selector indices start at 1 and count each operation separately. Other supported fields include `SelectSpells[2].SpellList` and `AddSpells[1].SpellList`. For `Merge`, quote each complete field name in the TOML table.

A new list reference must identify one stock `SpellList`. An existing reference may point to several stock definitions. In that case every definition must have enough distinct choices for the requested count. When editing a progression and its list together, GateKit checks the final list after all changes. A failed count check marks both histories in preview and prevents publication. GateKit modifies only the affected value spans in the prepared files.

### Loose assets

For matching destinations under `Data/Public/` ending in `.dds`, `.webp`, `.png`, `.gr2`, `.wem` or `.bnk`, the last provider in the content queue supplies the private file. This applies across `[package.deploy]` entries, `Replace` operations in `Changes.toml` and managed loose imports. Use identical path spelling. Conflicting case, tied positions or a missing rank prevent selection between competing providers.

For HUD icons under `Data/Public/<module>/GUI/Assets/` and `AssetsLowRes/`, GateKit also checks matching DDS members in enabled PAKs. A native loose icon takes precedence over a packed copy in the game. Once a GateKit mod contributes to the same path, the highest position wins across all three sources. If a packed icon wins, the private view uses the selected member as its loose file. The PAK stays intact. Each selected DDS member is limited to 32 MiB and all extracted icons together to 128 MiB. Other asset types do not inherit this PAK precedence rule.

### Game translations

For a handle shared with a GateKit export, GateKit compares the active game language first, then its parent languages and English. Within a language, stock text occupies position zero and the last matching provider wins. For example, an English-only override leaves the Russian stock translation in place when the game runs in Russian. A direct handle override inherits the source version when available. A grammatical variant can inherit the default entry's version.

Import loose translations with the `Data/Localization/<language>/` or `Data/Mods/<folder>/Localization/<language>/` hierarchy intact. Use BG3 language names such as `Russian` and `BrazilianPortuguese`. Both XML and LOCA support the game's speaker directories and listener suffixes. An import needs an unambiguous owner. Separate imports cannot claim the same loose translation path.

GateKit prepares exported game text in the private view under `Data/Mods/GustavX/Localization`. Leave the generated `GateKit.xml` paths and their grammatical variants free. When a native entry conflicts with an export, GateKit can update the corresponding loose file or a member of a managed, single-part, non-solid v18 PAK in the private view. It verifies the source digest and preserves unrelated entries. Original imports stay intact. Ambiguous winners, incompatible formats or a conflicting unmanaged file can prevent publication. Conflicts involving only native providers remain under BG3's control. Client translations create no extra game module.

### Deployment

Imports stage a verified replacement on the library volume. An inventory journal records the previous and incoming contents. An atomic receipts update commits the operation. If interrupted, recovery restores the previous version before commit or finishes cleanup after commit. Unexpected files prevent cleanup and are preserved for inspection. A changed managed installation must be reconciled by its owner before an update or removal. Close sessions using a package before replacing or removing it.
