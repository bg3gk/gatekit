# Build a mod

[SDK](README.md) · [Plug-in contracts](PLUGINS.md) · [Wasm tasks](WORLD.md#use-input-from-wasm-at-startup)

## Author projects

In a fresh directory, run `gatekit init --data --id example/lights` to
create a working data project with one Boolean field. Edit
`gatekit.toml`, run `gatekit validate gatekit.toml`, then
`gatekit package`. This workflow needs no Cargo installation or SDK
download.

Use a matching Manager and SDK. In the extracted SDK root, these commands
build two data-only examples. The first also works as a standalone BG3
PAK. The second needs GateKit to apply its field operation.

~~~text
gatekit validate sdk/examples/native-project/gatekit.toml
gatekit --project sdk/examples/native-project/gatekit.toml package --target both
gatekit --project sdk/examples/spell-patch/gatekit.toml package
~~~

Each example owns one UTF-8 `gatekit.toml`. Start with [Lanterns](examples/native-project/README.md)
for native metadata and [Pulse](examples/spell-patch/README.md) for a spell
patch. Pick a permanent lowercase `publisher/package` ID and a unique
BG3 module UUID. Include a version and attribution. Keep the same ID and
native keys across targets and languages.

- `[package]` declares identity, optional entry, compatibility and dependencies.
  `[package.resources]` maps package-local names to files or directories.
  Keep extra assets in `package/`. Place your mod's `LICENSE` and dependency
  notices (`THIRD_PARTY.md`) beside `gatekit.toml`. GateKit copies each
  file into the GKM if present.
- `[content]` describes targets, schemas, requirements and ordered operations.
  Put native resources under `Data/BG3` with their original game paths.
  Declare a module in `[[content.modules]]` to generate its meta.lsx.
- `[build]` selects the SDK release and Cargo package for a Rust entry.
  The `package.entry` suffix selects Windows x64 for `.dll` or
  `wasm32-unknown-unknown` for `.wasm`. Cargo.toml and Cargo.lock own
  Rust dependency resolution. Omit `[build]` for data-only projects
  and prebuilt entries. A prebuilt entry still needs `package.entry`.

`gatekit package` generates the delivery manifest and a deterministic
`index.cbor`, validates them and writes to `dist/`. In JSON output,
`package` reports the SHA-256 of the archive file in `sha256`. With
both targets, this is the GKM digest and `native.sha256` covers the PAK.
When checking a GKM, `validate` and `gatekit-validate` report the indexed
build identity in `sha256`. Use that digest to compare package contents.

Never add generated service members to `package/`.
`gatekit validate gatekit.toml` checks author inputs without running
Cargo or guest code. A Cargo project's index stays provisional until
the build finishes. Validate the resulting GKM to check the compiled entry.

### Edit a distributed package

Choose fresh destinations. Importing a native PAK preserves its bytes
under `package/content.pak`. For direct projection the input must be a
single-part, non-solid LSPK v18. Unpacking a GKM reconstructs
`gatekit.toml`, the native files in `Data/BG3` and the remaining assets
in `package/`. A preserved inner PAK stays intact. The original Rust,
comments and editable sources of compiled assets cannot be inferred.

~~~text
gatekit import-pak Lights.pak Imported --id example/lights
gatekit --project Imported/gatekit.toml package --target both
gatekit unpack Lights.gkm Editable
gatekit validate Editable/gatekit.toml --json
gatekit --project Editable/gatekit.toml package
gatekit --project Editable/gatekit.toml -p Study run
~~~

The final command packages the edited project as a GKM and deploys it
to the selected modded profile. A bundled DLL or Wasm module stays
[prebuilt](#author-projects). Validation reads
the compiled entry without loading it. Running the project executes the
entry, so choose a package you intend to run. Use a clean test profile
when the installed build has a different version or is unmanaged.

For a patch, only the owner declares its schema. Use
`gatekit validate Patch/gatekit.toml --schema Lights.gkm --json` or
`gatekit --project Patch/gatekit.toml package --schema Editable/gatekit.toml`.
Repeat `--schema` to supply additional owner packages, assembled loose
folders or project files. GateKit verifies the pinned digest and checks
the field paths, original values and actions. The report lists checked
and unchecked external schema IDs. With no owner, the index, metadata
and binary files remain available and field validity is unconfirmed.
These checks do not resolve the final queue or execute generators.

## Native projects

Run `gatekit init` in an empty directory. To work offline with a local SDK,
supply `--sdk-archive PATH --sha256 HASH` and have the pinned Rust dependencies
available. Change the generated plugin ID, title, description, author and
DLL name. Keep the build package name and version consistent with Cargo.
Commit the project, toolchain pin and Cargo.lock. Exclude `.gatekit`,
`target` and `dist`.

`build.sdk` selects the development kit independently of the runtime ABI.
Optional `build.features` lists single diagnostic Cargo features accepted by
`gatekit package --feature NAME`. The selected feature identifies the variant.
Both exports append `-NAME` before the extension. Unpacking preserves
the variant in `content.variant` so rebuilding keeps the same suffix.
Optional `build.files` lists exact relative paths under `package/`. An empty
list accepts all regular files.

## First build

Build the two cooperating native examples from the SDK root. Manager uses
their enclosing SDK when the version matches.

~~~text
gatekit --project sdk/examples/first/gatekit.toml package
gatekit --project sdk/examples/second/gatekit.toml package
gatekit validate sdk/examples/first/dist/Gatekit_First-1.0.0.gkm
~~~

Install and enable both GKM files in one modded profile. On startup look
for `Suggested brightness 0.75` in First Light's log. This is Observer's
reply to the [typed service](PLUGINS.md#typed-services) request.
For examples with no executable entry, try [Palette](examples/data/gatekit.toml) and
[Arcana](examples/resources/gatekit.toml). The kit also ships `gatekit-validate.exe` for
checking a GKM or an already assembled loose package independently of Manager.
Use `gatekit-validate --pack FOLDER NEW.gkm` to pack that loose package.
See `sdk/PACKAGES.md` in the extracted SDK for distribution and update rules.

## Resources and Prepare

A type ID is `publisher/package/type`. Only its owner declares the schema
in `[[content.schemas]]`. A patch pins the schema digest reported by
`gatekit validate` under `[content.requires]`. Use `[content.directories]`
to map a directory below Data to a declared or required type. Unknown and
ambiguous mappings fail validation. Each TOML document contains ordered
`[[records]]` with an ID, a field path and an action. Use `content.operations`
for explicit operations or `content.sources` for additional TOML files
containing operations. Omission, empty text, zero and false are distinct.
Reset uses the field's declared default. Delete removes the specified value.
Add avoids repeating a list item. Append preserves repetitions. Relative
insertions require a unique anchor. Native adapters support a subset of
these operations.

A Prepare generator declares its Wasm member, reads and writes under
`[package.generators.NAME]`. Build a Rust guest for `wasm32-unknown-unknown`
with private memory, no imports and no start function. Export
`gatekit_buffer` for 65,536 writable bytes and `gatekit:prepare@1` for the
callback ABI. Input is deterministic CBOR containing ordered pairs of a
declared key and its resolved value. Write a CBOR operation array to the
same buffer and return the byte count. Supply every declared output, with
ordinals starting at zero. Prepare runs before launch in dependency order.
Results contribute at their owner's position. Invalid graphs, budget
exhaustion and failed guests prevent publication of the new group.
See [Camp Supplies](examples/prepare/README.md) for a standalone Rust
generator that reads two records and creates their total.
