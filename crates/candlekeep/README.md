# Candlekeep

Candlekeep records names, aliases, comments and evidence for game binary locations. Its Rust API and CLI share a local SQLite database. Tadpole can read the same database while the game and other agents are running.

## Set up a catalog

Use `candlekeep.exe` from Tools or build it with Cargo. Keep the catalog on a local volume outside the toolkit directory. Start with a fresh database and the [portable catalog](data/catalog.jsonl). The Tools distribution provides the same `data/catalog.jsonl` beside the executable. The catalog works offline without game binaries.

```powershell
cargo build --release --locked -p gatekit-candlekeep
$ck = 'target/release/candlekeep.exe'
$db = 'candlekeep.sqlite'

& $ck --db $db import-portable crates/candlekeep/data/catalog.jsonl
& $ck --db $db images
& $ck --db $db resolve Application.UpdateClock
& $ck --db $db show ck:147
```

Run `init` instead of `import-portable` for an empty catalog. Give peer images that should be correlated the same product and build labels, with different variant labels. Use separate products for other binary families such as Toolkit and independent DLLs. Each image is identified by its full file SHA-256. `register-image` records the identity without indexing its functions. For an existing catalog, use `images` to look up the registered hashes.

## Restore and reconcile a catalog

`export-portable` streams a consistent snapshot of the durable tables in primary key order. It includes manual bindings, operation reviews, historical evidence, revisions and exclusions. Each record occupies one UTF-8 line. The trailer gives the revision, record count and SHA-256 of the header and records with LF endings. Review the output before sharing it. It contains private findings if the source catalog does.

Use a byte-preserving shell such as PowerShell 7.4 or later for stdout redirection. The destination catalog can be empty. No game image, index, original database or network is required at import time.

```powershell
& $ck --db $db export-portable > catalog.jsonl
& $ck --db restored.sqlite --json import-portable catalog.jsonl
& $ck --db restored.sqlite export-portable > restored.jsonl
Get-FileHash -LiteralPath catalog.jsonl, restored.jsonl
```

The files should be identical after a clean restore. Reimporting the same records preserves revisions. A later compatible history advances the catalog in a single transaction. An older shared history leaves later local edits in place. Divergent histories or ambiguous identities require reconciliation. A failed import leaves existing records intact. `export` is a smaller view of images and current symbols for inspection and omits parts of the history.

Every catalog includes storage for subjects and operation reviews. Candlekeep checks the required tables on open and leaves an incompatible database intact. Keep the original and its journal files together. Restore a verified portable export to a separate empty database and reconcile any local work before replacing the original.

### Hand off local work

Before closing a research session, run `candlekeep --db LOCAL check-shared
SHARED.jsonl` against the latest shared export. Success prints the shared
summary and means the local durable history is identical or a compatible
prefix. The check leaves the local catalog unchanged. A shorter history
can still contain unique observations.

If the check fails, verify the input and keep the local database, journals
and evidence. Give one catalog writer the base export digest and a private
portable snapshot of any unshared work. [Reconcile evidence](#reconcile-evidence)
before sharing a combined export. Map local identifiers in prose as well
as structured links. Check the reconciled copy against the new export and
keep the mapping for any rewritten references.

## Read observations and reviews

Use an ordinary symbol note for a short observation. Use a subject when a question has independent location, read or action evidence, multiple spellings or no known address. A subject ID stays fixed across renames. `subjects` returns every matching ID, including ambiguous aliases. `findings` returns the ordered history. `receipt` requires the exact subject and receipt key. It returns the observation with any current reviews that still refer to that particular sample.

The [Rust records](src/research.rs) carry an author, subject and typed fact. `record` takes one JSON object per line in dependency order. A single transaction appends new entries and preserves repeat submissions. Declare a subject before recording observations. A review selects an observation by key and inherits its exact target. Supply the previous entry's digest in `expected` when renaming or superseding a review. A withdrawal must also identify the verified observation. Each renderer, executable, module and operation has its own review history. Set `target.package` for resource packages. Such a target cannot verify a code location.

Each entry's digest covers the canonical Rust record including its source attribution. An observation's `source_sha256` identifies the underlying evidence. A `reference` can identify a missing receipt but cannot verify an operation. A `private` entry records a scoped read and the owner's receipt digest. Its body remains private. A `lead` preserves an unqualified source, including declarations that cannot establish live behavior. The [snapshot API](src/research.rs) can compare several subjects at one revision. A read sample remains usable through later verified reads of the same target, until a withdrawal or a change to an unverified state.

In JSON output from `findings SUBJECT`, match `finding.fact.key` to read an
observation. Only entries with an attached receipt support `receipt SUBJECT KEY`.
Pass the nested `finding.fact.receipt.key` for that lookup.

### Private receipts

Keep sensitive bodies in an owner-controlled file outside version control and release packages. Write one UTF-8 [PrivateReceipt](src/research.rs) per line. Its `observation_sha256` is the finding digest shown by `findings`. Its `body` is the original string, including its exact line endings. The public observation contains the SHA-256 of the body's UTF-8 bytes. For a save, the archive path and ordered module table remain inside the private body.

Use `candlekeep --db CATALOG receipt SUBJECT KEY --check-private FILE` to verify the local copy. This returns the observation digest, the byte count and verification result. Missing, duplicate, malformed and changed records fail the check. No referenced archive or profile is opened. An owner who needs the original text can call `ReceiptView::private_body` with a buffered reader. Keep that result private. Verification leaves the catalog, operation reviews and any withdrawals unchanged.

To check all private save references against a clean offline restore, set `CANDLEKEEP_PRIVATE_RECEIPTS` to the absolute path of the local JSONL file and run `cargo test --locked --offline -p gatekit-candlekeep --test catalog owner_can_verify -- --ignored`.

## Verify the SDL and portrait bindings

Set `$bin` to the verified Steam build 27290467 binary directory. Use a dedicated local database for a reproducibility check. The examples read the installed images without starting them.

```powershell
cargo run --locked --offline -p gatekit-candlekeep --example launch_window -- $db "$bin/SDL2.dll"
cargo run --locked --offline -p gatekit-candlekeep --example portraits -- $db $bin
& $ck --db $db resolve ecl::character_creation::IconDefinition::Update
& $ck --db $db export > bindings.jsonl
```

Both verifiers open the catalog read-only. The SDL verifier checks the image digest, the target of each x64 export thunk and the reviewed function and slot bindings. Each displacement must resolve to the correct entry in the same DYNAPI table. The portrait verifier checks both retail renderers against their image identities, unwind entries, instruction operands and embedded strings. The evidence distinguishes calls observed in the image from conclusions about when BG3 requests portrait regeneration.

## Reproduce BG3 observations

The catalog covers Steam builds 25605617 and 27290467, the shared Osiris DLL and the Toolkit 19988805 Noesis and Osiris exports. Each renderer and DLL has its own image identity. Identical copies share one identity, including the retail and Toolkit copies of `bink2w64.dll`. For the runtime tests, see [observations on Steam 27290467](data/runtime.md) and [UI and input on Steam 25605617](../live-provider/UI.md#engine-observations-on-steam-25605617).

```powershell
& $ck --db $db subjects 'Pause menu screen'
& $ck --db $db receipt ui.pause-menu.screen-observation dx11-2836-return
& $ck --db $db findings bg3.save.meta.module-short-desc
& $ck --db $db resolve ecl::EocClient::Load::StartupChoice
& $ck --db $db resolve bik::BinkManager::LoadVideo
& $ck --db $db resolve UI.MainCanvas.ClearStore
cargo test --locked --offline -p gatekit-candlekeep --test catalog
$env:BG3_BIN = $bin
cargo test --release --locked --offline -p gatekit-candlekeep --test catalog selected_images -- --ignored --nocapture
```

The first test checks a complete restore, reader queries, local edits and repeat imports. The optional second test indexes SDL2.dll and Osiris.dll from Steam 27290467 in an isolated cache. It checks cold, reused and rebuilt indexes against the same durable export. The performance lab reads the reviewed clock location from the source tree. Set `GATEKIT_CANDLEKEEP_DATA` to a directory containing `catalog.jsonl` to select a different copy.

Set `GATEKIT_INSTALLED_TOOLS` to the installed Tools directory to run the index test with its own `candlekeep.exe` and `data/catalog.jsonl`. The test invokes the executable with an empty PATH from a fresh working directory. It reports elapsed time for each process, including startup, and the size of the local index.

Static bindings identify locations. Notes marked **Observed** describe tested conditions and behavior. **Hypothesis** marks an inference that requires further evidence. In particular, `ck:146` retains a provisional Vulkan match. The combined XML and LOCA observation in `ck:147` does not establish managed import order.

### Reconcile evidence

1. Read each source at one revision. For SQLite use a read transaction including committed WAL pages, check foreign keys and compare the database and WAL digests before and after the read. Repeat the comparison if either changed. Keep unresolved data until the owner can verify it.
2. Compare images by full SHA-256 and symbols by ID, name, kind and location. Check spelling changes, revision order, binding method, all evidence and exclusions. Use `findings` to follow a subject across renames. Match the source digest, record key, observed target and trace. Compare each review separately for location, read and action, including withdrawals.
3. A pause-menu read can remain verified while its action is a candidate. For save metadata compare the locked save digest and the exact `meta.lsf` path ending in `ModuleSettings/Mods/ModuleShortDesc` with the owner's receipt. Preserve the recorded order and distinguish save-time declarations from the active package graph. Keep private receipt bodies at the owner. A digest alone cannot reproduce their contents. Navigation references with missing bodies cannot authorize any operation.
4. Restore an empty database, compare the canonical export and query representative exact addresses, observations and rejected operations. Run the checks again after discarding the disposable index. A missing historical executable prevents rebuilding its fingerprints and comparing code. Keep any unique index until the image or an independently verified equivalent is available.

### Verify the startup paths

1. Use Tadpole `pe-info` and Candlekeep `images` to identify the files. Compare each renderer against the corresponding earlier build with `match --target`. Review the callers and vtables for leaf functions, conflicting matches and matches without reference anchors. With Tadpole `disasm_file` and `xref_file`, use RVAs from the exact image.
2. Trace `ecl::EocClient::Load` through `InitialMovieArgument` and `GameStateStartLoading::MakeSimple`. An invalid FixedString leaves the first playlist empty while preserving progress. The normal path queues `LoadStateMovie`, then reaches `ShowMovie`, `NextVideo` and the Bink loader. Bink opens the physical archive separately after setting the file offset. The sound name comes from the video stem. Check the Toolkit BinkBinding exports and imports for the load and playback calls. Speaker output requires a separate audio test.
3. Follow `StartupChoice` to `Eoc::StartGame` for a test level. Compare `GameStateInit::LoadWork`, `SavegameManager::TryLoad` and the indexed `LoadGame` path with the EoC exports. A cold save launch uses `StartGameWithModuleSettings` and action 3 before queuing any menu resources. Preserve the first-time setup check. The `ShowFirstTimeSetup` default is true.
4. Inspect the CLR method bodies of `EoCPlugin.EoCPluginClass.Load` and `EoCPlugin.BrowserPluginHelper.LoadSaveGame` using the recorded metadata references. Compare the EoCNet `ServerCommand::Loadgame` export with the connected retail client. The editor has a host when it sends message 181. The cold retail path must start a server first.
5. Compare client and server logs on the same slot. Keep `InitMenu` and confirm the exact save request, level and `Running` without an earlier `LoadMenu` or `Menu`. Repeat with a fresh in-game save and a cold Continue launch. For the intro, compare frames with playback enabled and disabled on the same profile.

## Record a finding

Use a separate private database for a new investigation. This example requires the verified Steam 25605617 pair in `$bin`. RVAs accept decimal or hexadecimal with a `0x` prefix. Record the observation and bind the peer only after reviewing the indicated code.

```powershell
$private = 'controller.sqlite'
$dxHash = (& $ck --db $private --json register-image "$bin/bg3_dx11.exe" --product bg3 --build 25605617 --variant dx11 | ConvertFrom-Json).sha256
$vkHash = (& $ck --db $private --json register-image "$bin/bg3.exe" --product bg3 --build 25605617 --variant vulkan | ConvertFrom-Json).sha256
& $ck --db $private at $dxHash 0x57dc00
$symbol = & $ck --db $private --json symbolize $dxHash 0x57dc00 --kind function --name TranslateSdlControllerEventsCandidate --author researcher | ConvertFrom-Json
& $ck --db $private note $symbol.id 'Observed in the controller event path' --author researcher
& $ck --db $private match $dxHash 0x57dc00 --target $vkHash --local "$bin/bg3_dx11.exe" --local "$bin/bg3.exe"
& $ck --db $private bind $symbol.id $vkHash 0x57e8d0 --length 871 --evidence 'Reviewed both function bodies and corresponding call sites' --author reviewer
& $ck --db $private resolve TranslateSdlControllerEventsCandidate --image $vkHash
```

Omit `--name` to record an unnamed finding. `search` finds substrings in names and aliases. `resolve` lists all exact matches, and `at` lists every symbol bound to the exact image and RVA. Multiple symbols at one RVA can describe code folded by the linker. `bind` preserves each author's evidence at that exact location. Submitting the same note twice for a symbol and author leaves the revision unchanged.

Rename using the revision returned by `show`. Candlekeep keeps the former name as an alias. A concurrent change returns exit code 2 with the current symbol in JSON mode.

## Correspondence between executables

`match --local` prepares each selected catalog image on demand before comparing it. Repeat `--local` for each path. Use `select-image <path>` to inspect the indexed and skipped counts, cache size, reuse and eviction. With `--json`, the report includes the full SHA-256 of each evicted image. To investigate an unregistered image, supply its temporary labels with `index <path> --product <product> --build <build> --variant <variant>`. This opens the catalog read-only.

Candidates stay provisional even when the normalized body is unique on each side and corresponding references support it. Review callers, reference conflicts and instruction-shape matches. Use `bind` to record a reviewed mapping and `unbind` to withdraw one. Older catalogs can still contain inferred bindings marked `matched`. Indexing, comparing and rebuilding leave all findings and revisions unchanged. A mapping supplies code location metadata for research.

The index covers suitable AMD64 PE runtime-function records. Leaf functions without a runtime-function record, excluded chained fragments and undecodable bodies can still be recorded manually. After an update, register the new image identity separately. Use `match --target` with an exact peer hash for comparisons across builds or products.

### Local index storage

Tools stores fingerprints next to the catalog in `<catalog>.indexes.sqlite`. This local cache contains source paths. Keep it outside Git and release packages. A complete index is reusable only for the selected image SHA-256 and algorithm version. The cache publishes each scan atomically. Neither catalog lookups nor the player installation require it.

The cache database is limited to 1 GiB. Allow additional space for the SQLite rollback journal during publication. When space runs out, Candlekeep checks older entries in insertion order and evicts only those whose source files still match the indexed digest and algorithm. If no safe replacement fits, publication fails and the previous index remains intact.

To test rebuilding, use a dedicated restored catalog and select copies of locally available images. Close the readers and writers, discard only this test cache and repeat the same `match --local` command. Compare the candidates and portable export before and after. Older catalogs may contain embedded indexes. They remain untouched. Preserve unique evidence before retiring any index. Without an exact image or usable cache, comparisons are unavailable and the catalog still answers `show`, `at` and `resolve`.

## Automation and the Rust API

```powershell
& $ck --db $db --json watch --after 42
& $ck --db $db export
```

`watch` emits revisions in commit order. Save the last revision to resume and use `--once` to drain currently committed changes. With `--json`, each watch event occupies one line. Both export commands always write JSON Lines. Other commands return a single JSON value when invoked with `--json`.

Use `gatekit_candlekeep::Store::from_portable` to load the verified stream into a read-only in-memory database. For an existing database, use `Store::open_read_only` with `at` and `at_many` for current lookups. The batch API returns one list per requested location from the same read snapshot. Call `select_image` on a developer worker before `match_location` to prepare a known image. Use `index_image` for temporary labels. The library also exposes `search`, `resolve`, `changes_since`, `export_portable`, `import_portable` and the mutation operations used by the CLI.
