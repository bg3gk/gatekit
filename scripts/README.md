# GateKit developer tools and release builds

## Install and verify

After installation, run `gatekit tool NAME` from any folder with `gatekit` on PATH. Use `tadpole`, `candlekeep`, `dev` or `i18n` for NAME. The examples below use the standalone programs.

`GateKit-Tools.zip` includes [Candlekeep](../crates/candlekeep/README.md), [Tadpole](../crates/tadpole/README.md) with DBI, its C ABI and header, `gatekit-dev`, `gatekit-i18n`, NASM, Ghidra, a JDK and guides. Players need only Manager. Mod authors can install the SDK separately.

Use **Dev Tools** in GateKit Manager or the adjacent `gatekit.exe`. The default installation directory is `Tools` beside the manager. To choose another location, add `--dest DIR` to the install command. Choose a separate tools folder outside game profiles.

```text
gatekit tools install --from GateKit-Tools.zip
gatekit --json tools status
gatekit --json tools verify
gatekit tools repair --from GateKit-Tools.zip
gatekit tools update --from GateKit-Tools.zip
gatekit tools remove --confirm
```

Status and verification report the version, directory, allocated bytes, readiness and any missing or changed files. Close running tools before replacing them. Repair restores missing files. If you changed a managed file, preserve your copy and reconcile it before updating. Removal leaves unrelated files in place.

For online updates, set a public GitHub repository with `gatekit settings --repository https://github.com/OWNER/REPOSITORY`. Run `gatekit --json tools update --check` to inspect the latest stable SemVer release. GateKit requires a matching `GateKit-Tools.zip` and SHA-256 digest. A check reports why no update is available when any requirement is missing. Run `gatekit tools update` to install an available release.

For standalone use, extract the whole ZIP into an empty writable directory. Keep its layout intact, then run `tadpole.exe doctor` and `candlekeep.exe --version` from that directory. Candlekeep requires an explicit `--db` path for catalog operations. Tadpole keeps Ghidra caches and temporary files inside the selected project. The manager CLI ships in `GateKit-Manager.zip`. No installer, service or PATH change is required.

## Developer console

From the installed Tools directory, replay the [bow example](../crates/workbench/examples/inspect.jsonl) with `gatekit-dev.exe --offline examples/inspect.jsonl`. The final record reports the change in `drawn` from false to true. The replay needs neither a game session nor an SDK.

For [live inspection](../crates/host/DEVELOPER.md), start a test profile with `gatekit run -p Lab --develop`. Set `GATEKIT_HOME` to the absolute Manager directory and run `gatekit-dev Lab` in a second terminal. An absolute profile path also works without setting this variable.

## Build Manager and the SDK

Use the pinned Rust MSVC toolchain on Windows x64 with the
`wasm32-unknown-unknown` target installed. Put NASM 3.01 on PATH to build
Desktop's AVIF dependencies. Desktop enables the `portraits` feature
of Manager and Game. The standalone CLI builds without NASM.
The packaged application includes the codecs.
Run the build commands from
the GateKit workspace root. Fetch dependencies before working offline.

```text
cargo fetch --locked
cargo run --release --locked --offline -p gatekit-game --bin gatekit-package
```

The packager builds Manager and the validator, checks the extracted
Manager and builds native and Wasm examples against the extracted SDK.
Run from an x64 MSVC developer prompt to check the extracted SDK header
in C17 and C++20. The packager uses `GATEKIT_CL` if set, otherwise it
looks for `cl.exe` on PATH and reports a skipped check if unavailable.
Check `GateKit-Manager.zip` and `GateKit-SDK.zip` against
`target/dist/GateKit-Bundles.sha256`. To check only the SDK, append
`-- --sdk-only` to the command. This places the SDK and its checksums
under `target/dist/sdk`. Set `CARGO_TARGET_DIR` to choose a different
output root. Manager and the SDK build independently of the Tools bundle.

The SDK check rebuilds both rustdoc references from the extracted archive
and compares the InAPI catalog with `sdk/inapi.json`. To generate the
references and print just the catalog as JSON from a checkout, append
`-- --inapi-catalog` instead. Its links start at the Cargo target directory.

## Third-party notices

Keep the project inventory in `THIRD_PARTY.md`. Each packager selects
the relevant entries and appends required texts to its copy. Components
such as the JDK, Ghidra and rustdoc retain their original notices.

When updating Frida devkits, compare
both libraries with the release's releng submodule and its
[dependency pins](https://github.com/frida/releng/blob/a76acfc2b5f42ec11a630b98ee86fb494764ca6c/deps.toml).
Refresh the texts and index under `scripts/notices/frida`. Coverage includes
library inputs that the final linker may discard.

Both packagers use Cargo's compiler artifacts, including cached outputs,
build dependencies and procedural macros. This covers the Windows
builds and Tools' Wasm libraries, including code the linker may discard. The SDK inventory
covers the shipped validator. Dependencies compiled later by SDK users,
the Rust sysroot and internals of separately supplied binary tools are
outside the Cargo inventory.

The standard library inventory covers the whole library across platforms.
When updating Rust, compare the inventory and license files under
`share/doc/rust` in `rustc --print sysroot` with the previous release.
Update paths and SHA-256 values in `scripts/notices/rust/library.json`.

Keep the standard crates.io cache from `cargo fetch --locked` available
when packaging. The packagers check each cached `.crate` against the
corresponding lockfile and read notice files at any depth.
For new dependencies check embedded components
and license alternatives. Record source comments as inclusive line ranges
in `scripts/notices/rust/embedded.json`. For missing or additional texts
save original bytes under `scripts/notices` and record the source URL,
version, path and SHA-256 in `scripts/notices/rust/index.json`. Mark
`package_license` only for the package's own license. Recheck these
entries when updating a crate. File names alone cannot identify all
attributions or establish distribution rights.

After building all three archives, set `GATEKIT_DIST` to their absolute
directory and run `cargo test --locked --offline -p gatekit-game --test notices -- --ignored`
to check the text references, supplemental sources and shipped Wasm libraries.

## Prepare Tools inputs

Use Windows x64 with the system `tar.exe` (XZ support) and WinLibs NASM 3.01 with zlib1.dll 1.3.2 on PATH. The Tools packager downloads the Windows archives pinned in `scripts/tools.json` from GitHub Releases and PyPI. It checks the size and SHA-256 before extraction on every build. No Python installation is needed.

| Input | Local override |
| --- | --- |
| Temurin JDK 25.0.5+8 and Ghidra 12.2 | `--tool-bundle DIR` |
| Frida Core 17.9.5 x64 devkit | `--devkit DIR` |
| Frida Gum 17.9.5 x64 devkit | `--gum-devkit DIR` |
| libclang 18.1.1 | `--lib-clang DIR` containing libclang.dll |

Only missing inputs without an override are downloaded. A DBI-only build needs both Frida devkits and libclang. The packager builds the Rust agent with Gum and embeds its DLL in both `tadpole.exe` and `gatekit_tadpole.dll`. Both use Frida Core. No separate agent file is needed in Tools.

For a custom tool bundle, verify its origin independently. Each item in `INTEGRITY.json` under `entries` must provide a relative `path` and its `sha256` digest. The packager checks each selected file under `tools/jdk` and `tools/ghidra`.

The output root is `CARGO_TARGET_DIR` or `target`. It contains `portable`, `tadpole-sdk`, `dist` and `tools-cache`. Only verified archives persist in the cache between builds. If verification fails, remove the named corrupt archive and rebuild online. To reclaim all cache space, remove `tools-cache` while no Tools build is active. An interrupted build may leave a `staging` directory there.

Cargo's `--offline` controls Rust dependencies only. After a successful online build, pass `--offline` **after** the argument separator as well to prohibit Tools downloads. For example, end the command with `-- --offline --quick`.

The build also pins both devkits’ headers and libraries, NASM and zlib by SHA-256.

## Build and verify Tools

```text
cargo fetch --locked
cargo test --locked --offline --workspace --all-targets -- --test-threads=1
cargo run --release --locked --offline -p gatekit-game --bin gatekit-tools-package -- --check-install
```

The packager builds Candlekeep and [Tadpole with DBI](../crates/tadpole/README.md) from this checkout and verifies each ZIP member. The optional `--check-install` exercises the manager's local installation code under the build directory. It verifies installed files, compares the installed `tadpole api --full` catalog with `api.json` and checks the reported DBI build flag. This check reads descriptors without running the listed operations. It also restores and exports the Candlekeep catalog, replays the bow example with an empty PATH, repairs a missing `gatekit-dev.exe`, removes the tools and confirms that an unrelated file survived.

Outputs under `target/dist` are `GateKit-Tools.zip` and `GateKit-Tools.sha256`. Pass `--quick` for subsequent builds to reuse unchanged compressed members after checking the previous ZIP. Every new archive is verified in full. If a build stops unexpectedly, inspect `target/dist/.tools-package` and `.tools-package-retry` for an active writer or a `previous` rollback directory before reusing the output location.

Add `--repository OWNER/REPO` to record an update repository in `gatekit-release.json`. The build never publishes artifacts.
