# Tadpole

Tadpole inspects Windows AMD64 memory and machine code through a Rust API, CLI or persistent JSONL session. The debugger attaches for the duration of an observation. An optional trace collector uses Gum. You can follow changing addresses and save results within the same game instance.

BG3 tests traced a Tab press to the instructions that write to the input queue and recovered their C representation. For longer measurements, account for gaps in coverage. Thread initialization can clear a hardware watchpoint, and an instrumented thread that blocks can delay unloading Stalker.

`job_status.failed` includes detachment and restoration errors even when hits were saved. `done:true` means the worker finished. Check `stop_error`, `detached`, `registers_restored` and `cleanup_errors` in `job_result`. The `cleanup_thread_exits` field records suspension failures and the outcome of a separate exit check for the specific thread.

## Inspect a function

See the [DX11 comparison](INSPECTION.md) for a measured example where Ghidra showed a float but the machine code increments an integer.

Check Candlekeep first. Find the start of the relevant PE range with
`file-function-at`. Supply that **RVA** to `inspect-file`. These examples
use Steam build 27290467 DX11. Choose a private writable project directory.

~~~text
tadpole --candlekeep catalog.sqlite inspect-file bg3_dx11.exe 0x5889e0 --project-dir analysis --xrefs --view report
tadpole inspect-file bg3_dx11.exe 0x3ac8210 --view fields
tadpole inspect-file bg3_dx11.exe 0x3d01a10 --view asm
~~~

Omit `--view` for JSON. The response goes straight to stdout. The JDK and
Ghidra need local project and cache storage for decompilation. They run in
an external worker. The first request imports the image. Subsequent requests
reuse the project for the same file name and SHA-256. Use one writer per project.
`--no-code` skips that work and needs only the image. `doctor` reports
packaged tool availability. For a source build pass `--java` and `--ghidra`
or place the matching tools beside Tadpole.

Some leaf functions have no PE runtime-function record. Establish the
entry and end independently from exports, callers and disassembly. Pass
the byte count with `--function-size` (`function_size` in JSON). Repeat the
same size with `--from-listing`. Tadpole requires 1–65536 file-backed bytes
in one executable section, complete decodable instructions and no overlap
with a PE runtime-function record. It labels the range as caller-supplied.
These checks cannot establish where a function starts or ends.

| View | What to look for |
| --- | --- |
| `report` | Read named pseudocode, notes, memory operands, optional callers, instructions and candidate observation points together. |
| `code` | Follow branches and loops in the Ghidra reconstruction. Compare inferred casts with the instructions. |
| `asm` | Check the instruction RVA, operation, branch and operand. |
| `fields` | Find explicit memory accesses by byte offset, direction and width. This excludes implicit stack and string operands. |
| `rust` | Read those same effects in Rust-like notation. `read::<u16>(RBX+0x150)` means a two-byte load. This projection omits values, control flow, ownership and lifetimes. |
| `json` | Select `code`, `candlekeep`, `assembly`, `hex`, `calls`, `accesses`, `xrefs`, `warnings` and `timing_us` programmatically. |

Agents can use one persistent session. Send the same requests to the Rust
`Session::execute` API or through `tadpole_request` in the [ABI](include/tadpole.h).
Use `inspect::render` in Rust to change views of a result without another import.

~~~jsonl
{"op":"candlekeep_open","path":"catalog.sqlite"}
{"op":"inspect_file","path":"bg3_dx11.exe","rva":"0x5889e0","project_dir":"analysis","xrefs":true}
{"op":"inspect_file","path":"bg3_dx11.exe","rva":"0x3ac8210","code":false}
{"op":"inspect_file","path":"bg3_dx11.exe","rva":"0x3ac8210","view":"rust"}
~~~

A named text view returns `text`, identity, warnings and timing without the
other views. The `asm`, `fields` and `rust` views skip Ghidra automatically.
For the complete structure omit `view`. In JSONL and the C ABI successful
data is wrapped in `result`. The CLI prints text views directly.
Rust `Session::execute` returns that value directly. Check success when
switching catalogs. A failed open leaves the previous selection intact.
Use `begin_rva` for a file-backed executable unwind range of 1 to 65,536
bytes. The `decompiler_address` and `calls[].target_va` fields are preferred
virtual addresses. For an incomplete import first inspect the diagnostics.
Keep the failed project intact and choose a new private directory if needed.

Candlekeep comments precede the body in JSON. `candlekeep.header_bytes` is
the UTF-8 byte offset of the named body. Human views put the body first.
A missing backend can yield `code:null` with diagnostics while the PE
analysis remains available. Always check warnings. Use `disasm_file` for
per-instruction flags and register effects and `read_file_rva` for table data.
An unwind range can be a fragment. Linear disassembly can include padding
or data. Static references cover direct branches and RIP-relative operands
in unwind ranges. Zero hits do not exclude a virtual call.

Check `candlekeep.catalog_revision` for the snapshot used by all token
lookups. Only observed or reviewed bindings can supply a replacement name.
An instruction address only suggests where to observe. To verify a path,
use [a live observation](#persistent-sessions-and-background-jobs) on the
identified process. A breakpoint captures the instruction about to execute.
A data watch captures state after the access.

## Quick start

`GateKit-Tools.zip` includes `tadpole.exe`, a JDK, Ghidra and NASM. To use the bundle with the source examples below, skip `cargo build` and replace `target/release/tadpole.exe` with the path to the bundled executable.

```powershell
cargo build --locked -p gatekit-tadpole --release
target/release/tadpole.exe --help
target/release/tadpole.exe doctor
target/release/tadpole.exe processes
target/release/tadpole.exe --pid 1234 modules
target/release/tadpole.exe --pid 1234 read 0x140000000 64
target/release/tadpole.exe disasm-bytes 0x140000000 '48 89 5c 24 08 c3'
target/release/tadpole.exe encode i32 -42
# List all operations, parameters and results.
target/release/tadpole.exe request '{"op":"help","full":true}'
# Start a persistent session with one JSON request per line.
target/release/tadpole.exe
# Run a script that retains state between lines.
target/release/tadpole.exe run commands.jsonl
```

The response is `{"id":...,"ok":true,"result":...}` or `{"id":...,"ok":false,"error":"..."}`. An error on one line leaves the session open. The process exits with code 1 if any request failed. Standard output contains only protocol responses. The human-readable `--pretty` option allows responses to span multiple lines. Use `request-file` to read complex JSON from a file.

Ordinary numeric fields accept a JSON integer, a decimal string or a hexadecimal string prefixed with `0x`. For example, `"16"` means decimal 16 and `"0x16"` means 22. Nested typed structures and the DBI function array currently take JSON integers. Pass scalar values as strings such as `"-42"` and `"1.5"` to preserve u64 and i64 precision outside JavaScript’s exact integer range.

For JSON libraries that use doubles, include `lossless:true` in each request. Integers outside ±(2^53−1) return as decimal strings. This preserves FILETIME and full u64 register values. Use strings for large IDs. `explain_hit` accepts registers in either format.

Send `{"op":"help","full":true}` for the complete built-in reference or `{"op":"help","operation":"watch_start"}` for one operation. The same reference is in [api.json](api.json).

To check decoding and instruction signatures offline, run `tadpole disasm-bytes` and `tadpole signature` with a known byte sequence. Neither needs a running game. Use `pe-info`, `pe-imports`, `pe-exports` and `file-function-at` to inspect a PE file. To decode a file-backed range, pass the image path, RVA and byte count to `tadpole request '{"op":"disasm_file","path":"sample.exe","rva":"0x1000","size":32}'`.

## From an action to machine code

1. Record the PID, `modules`, `image_hash`, game build and process creation time. Store addresses in the knowledge base as module + RVA + SHA-256.
2. Locate the data with `encode` followed by `scan` or `scan_all`. For an unknown value, run `scan_begin` and repeat `scan_refine`. For the entire process, use `capture_all` followed by `scan_from_capture`. Repeat the action and negative controls.
3. Run `watch_start` on a candidate. Wait for `job_status.ready:true`, perform the action and collect hits with registers, memory at the captured pointers and stack frames. For a data watch, RIP points **after** the instruction.
4. `explain_hit` lists candidate preceding instructions, effective addresses and decoding ambiguities. Check boundaries and references with `function_at`, `disasm`, `xref` and `cfg`. Even a single structural match cannot establish what a field means.
5. To narrow the search, collect native `coverage` for the same function set in control and action windows, then run `diff_traces`. Once the scope is smaller, `breakpoint` stops immediately before the instruction and `trace` single-steps the selected thread.
6. Use `inspect_file` with `xrefs:true` at the verified range start for annotated Ghidra pseudocode alongside instructions. `decompile` allows finer control of a project. Check split ranges and inferred types.
7. `name` saves a name and supporting evidence. `disasm` annotates exact named addresses, call targets and RIP-relative targets. Use `layout_define` to record a data structure and `save` to save the investigation. Individual artifacts remain alongside it.

In a live BG3 keyboard test, the control window recorded 0 function entries and the keypress window recorded 2. Two hardware stops captured event codes 0x300 and 0x301 with Tab arguments. The test also produced a stack leading to the handler, decompiled C for the target and 64 single-step events. These observations establish event routing. The full behaviour of the key may span several functions.

## Comparing saved observations

`trace_summary` reports the SHA-256 and size of the parsed file, the requested scope and the threads that appear in saved events. `diff_traces` compares control and action windows from the same process instance with matching collection parameters. For a repeat check, pass `control_sha256` and `action_sha256` from the original summaries. `evidence_limits` reports metadata gaps, losses, incomplete shutdown and uncertain detachment. The ranking shows changes in each event’s share of the capture.

Pass two saved `result` objects from `location_read` to `location_compare` as `before` and `after`. The offline operation checks that the recipe and process instance match. It reports changes to the address and pointer chain, plus the count of changed bytes. The memory owner’s lifetime between reads remains unknown.

## Persistent sessions and background jobs

```jsonl
{"id":1,"op":"attach","pid":1234}
{"id":2,"op":"watch_start","address":"0x10000100","size":4,"duration_ms":10000,"max_hits":100,"stack_frames":16,"memory_probes":[{"register":"rsp","size":64}],"output":"research/session/watch.json"}
{"id":3,"op":"job_status","job_id":1}
{"id":4,"op":"read","address":"0x10000100","size":4}
{"id":5,"op":"mark","label":"action performed"}
{"id":6,"op":"job_cancel","job_id":1,"wait":true}
{"id":7,"op":"job_result","job_id":1}
{"id":8,"op":"job_forget","job_id":1}
```

Perform the action after `ready:true`. The `hits` status field counts hits already received. `watch_start`, `breakpoint_start` and `trace_start` require a running persistent session or Rust `Session`. A one-shot CLI invocation ends the session immediately after the response, cancelling the job. `jobs` lists jobs. One native debugger job can run at a time. The session retains up to 32 completed results until `job_forget`. Both `attach` and `detach` cancel and join workers while preserving their results. Closing the session also runs cleanup. The optional `output` path saves the result with the PID and process creation time in a new file.

Synchronous `watch`, `breakpoint` and `trace` operations are available directly from the CLI. Tadpole creates `ready_path` once observation is armed so another controller process can time the action precisely. `registers` and `stack` capture the specified thread’s context. Editing registers requires the expected previous value and `attach write:true`.

To follow work across threads in one observation, add up to three distinct instruction
addresses with `breakpoint ADDRESS --also ADDRESS --max-hits 2`. For `breakpoint`
and `breakpoint_start` in JSON, use `"also":[{"address":"0x10000200"}]`.
All points share the condition, probes, duration and total hit limit. Any point can
consume the entire limit. For multiple points, `watch_slots` identifies the triggering
slot and its first byte. Match arguments or a work item across hits before inferring
a handoff. Single-step traces still take one trigger.

For a `read_write:true` hardware watch, pass `access:"any"` to `explain_hit`, or `"read"` when looking for a load. The default `"write"` applies to stores. If the instruction overwrote the register used as its address, the post-instruction context cannot recover the old pointer. In that case `effective_address` remains unknown and the candidate is unconfirmed.

At shutdown, the native debugger restores its DR0/DR6/DR7 and TF/RF state at a process-wide debug stop, then verifies detachment. For a regular watch or a trace before its first hit, a timeout may use a short-lived Windows `GetCurrentThreadId` thread to obtain a CREATE_THREAD stop. Once TF is active, timeout and cancellation wait for a real trap on the selected thread. A stop on another helper thread cannot rule out a pending #DB. A kernel wait can therefore delay cleanup until the selected thread returns. For potentially long waits, use a managed background job and monitor its status.

A stress test exposed a separate missed hardware watch on a thread during cold initialization. Late restoration of the startup context can clear DR0/DR7. `coverage_lost_threads` and `stop_error` report detected slot loss and the results remain partial. `coverage_complete:false` is unconditional. Zero hits cannot rule out accesses. Check `detached`, `registers_restored`, `cleanup_errors`, `interruption_thread_exited` and the coverage fields. A single successful run cannot establish that this limitation has been fixed.

## Refining value scans

```jsonl
{"op":"scan_begin","directory":"research/session/scan-0","address":"0x10000000","size":1048576,"type":"f32","alignment":4}
{"op":"scan_refine","source":"research/session/scan-0","directory":"research/session/scan-1","mode":"decreased"}
{"op":"scan_refine","source":"research/session/scan-1","directory":"research/session/scan-2","mode":"equal","value":"42.5"}
{"op":"scan_results","source":"research/session/scan-2","offset":0,"limit":100}
```

Each generation gets a new directory containing a baseline, bitmap and checksum. The previous generation stays intact. A failed read or checksum aborts the new generation. It is ready only once the final `scan.json` exists. Relative filters compare against the previous generation. To compare against the original, restart refinement at `scan-0`. `scan_results` returns the stored values without taking new live readings.

Supported types are `u8`, `i8`, `u16`, `i16`, `u32`, `i32`, `u64`, `i64`, `f32`, `f64` and `bool`. `changed` and `unchanged` compare bits. `increased`, `decreased`, `equal` and `not_equal` compare numeric values. NaN is unordered and +0 and -0 compare equal numerically. Alignment uses the absolute address. Direct `scan_begin` is limited to 1 MiB. For larger areas, use a disk-backed `capture_all` with an explicit byte budget followed by `scan_from_capture`. Short overlapping baseline records join adjacent checksum-verified chunks. Each scalar crossing a boundary counts exactly once, even if it spans several small chunks. Gaps remain separate. Overlaps may make the baseline slightly larger than the original capture. Snapshots are non-atomic, and a matching virtual address cannot establish allocation identity.

Stateless `snapshot`, `diff` and `filter` operations suit small ranges. `filter type:i32|f32|...` enables typed comparisons. The older `width:1|2|4|8` form uses unsigned little-endian values. `compare_captures` compares matching chunks in two verified captures.

For a bounded process scan, run `tadpole --pid PID scan-all '48 8b 05 ?? ?? ?? ??' --all-readable --max-bytes 268435456 --duration-ms 2000`. The byte budget counts attempted reads, including failures. The time budget is checked between synchronous reads and cannot impose a strict deadline on Windows API calls. `attempted_bytes`, `scanned_bytes`, `stop_reason`, `truncated` and `unreadable` distinguish matches from areas left unexamined. Without limits the scan traverses all selected readable ranges. `scan` alignment uses the absolute virtual address.

## Names, layouts and owners

```jsonl
{"op":"name","module":"bg3_dx11.exe","rva":"0x123400","name":"InputEventDispatcherCandidate","verified":false,"evidence":["control/action trace + breakpoint arguments"]}
{"op":"symbolize","address":"0x140123400"}
{"op":"layout_define","layouts":{"Event":{"name":"Event","size":32,"fields":[{"name":"type","offset":0,"value":{"kind":"scalar","type":"u32"}},{"name":"key","offset":20,"value":{"kind":"scalar","type":"i32"}}],"evidence":["captured event records"]}}}
{"op":"layout_read","name":"Event","address":"0x10001000","max_depth":4}
{"op":"save","path":"research/session/research.json"}
```

`verified:true` requires an image SHA-256 and evidence. Verification remains the author’s assertion. Earlier names are retained in revisions. `disasm` shows exact names. `symbolize nearest:true` explicitly flags uncertain function ownership for the nearest preceding entry. The SHA cache tracks file size and modification time. `refresh:true` forces a new hash. Check live bytes separately because the file hash cannot rule out in-memory patches.

Layouts support scalars, bytes, UTF-8 and UTF-16 strings, arrays, inline structures and pointers to other layouts. Inline cycles are rejected. Depth and read/output budgets bound pointer cycles. The reader rechecks each pointer after reading its children and preserves per-field errors in the result. `build:{module,sha256}` binds a layout to an image. The researcher supplies names and types. Tadpole does not infer ECS semantics.

`location_read` and `location_watch` describe a movable field with an absolute or module-relative root and offset, dereference and index steps. Optional `identity:{offset,expected}` checks owner bytes. The chain is checked again, although ABA and allocation reuse remain possible. A windowed location watch exposes reattachment gaps and classifies unstable segments. `pointer_scan` finds reverse chains within a specified range using positive offsets. Check chain stability separately.

Set `pointer_scan negative:true` to allow negative offsets. The search indexes pointer values and excludes repeated pointer slots within a chain. The specified range and relative 8-byte alignment still limit the search. Repeating it in the same virtual range cannot establish owner stability.

## Offline references

Use `{"op":"xref_file","path":"sample.exe","targets":["0x1234",5678]}` to find direct branches and RIP-relative operands pointing to specific RVAs. Each result identifies the runtime function entry, instruction RVA, target RVA and reference kind. Check `truncated` before interpreting an absent match. Decoding starts at PE unwind entries, including chained records. Leaf code outside these ranges, indirect calls through registers and data pointers in tables require separate review.

## Candlekeep

Connect a catalog with `--candlekeep PATH` or a `candlekeep_open` request. Tadpole shows exact names for instructions, direct branch targets and RIP-relative references. All matches are retained. Each read sees the latest available committed database revision. If a database read fails, `candlekeep_error` on the first instruction records the error and the disassembly remains available.

```powershell
tadpole --pid 1234 candlekeep-observe 0x140012340 --artifact research/session/action.json
tadpole --pid 1234 --candlekeep research/candlekeep.sqlite candlekeep-at 0x140012340
tadpole --pid 1234 --candlekeep research/candlekeep.sqlite disasm 0x140012340 64
```

`candlekeep-observe` returns the loaded image name and path, SHA-256, RVA, PID and process creation time. If you specify an artifact, the response includes its reference, length and SHA-256. Pass the image identifier and RVA to Candlekeep when assigning a name or binding an existing symbol. For a binding, send the artifact reference and digest as evidence. Once the record is committed, repeat the read in the same Tadpole session.

## Writes, freezes and machine code

`write` requires `expected` and `bytes` and verifies the result by reading it back. `freeze_start` creates a managed worker. `freeze_status` reports errors and the write count. `freeze_stop` stops the worker. `attach write:true` requests the necessary access rights. The one-shot CLI supports synchronous `freeze`.

`views` shows hexadecimal, binary, decimal and UTF-8 representations. Optional `type` and `assembly` fields add scalar values and disassembly. `disasm` supports Intel, MASM, NASM and GAS syntax, lists register and memory effects and shows direct references. `cfg` and `xref` leave some indirect branches unresolved. `pe_info`, imports, exports and functions operate on a file without launching it. The PE exception table can contain function fragments and may omit leaf or dynamic functions. `resolve_export` follows forwarders in loaded DLLs without assuming ASLR matches the local process. API-set contracts still need explicit resolution.

`relocate` uses the iced block encoder to adjust branches and RIP-relative addresses. `encode_branch` produces a register-preserving JMP or CALL. `tadpole assemble bundled patch.asm research/session/assembly 0x140000000` runs the bundled NASM and saves the source, listing, diagnostics and binary. You can replace `bundled` with the absolute path to NASM. In JSON, omitting `executable` selects the bundled copy. These operations leave game memory unchanged.

`signature bytes:hex` builds an instruction-aligned pattern that masks RIP-relative displacements and relative branch targets. It retains ordinary immediates by default to distinguish similar actions. `displacements:true` and `immediates:true` extend masking. The result works with `scan` and `scan_all`. Verify matches by disassembling the new build and observing its behaviour.

Use a persistent JSONL session for a reversible replacement of a known instruction sequence. Preparation checks the current bytes, equal sequence lengths, decoding and the executable region.

```jsonl
{"op":"patch_prepare","address":"0x140012340","expected":"b8 29 00 00 00 c3","bytes":"b8 4d 00 00 00 c3"}
{"op":"patch_apply","patch_id":1}
{"op":"patch_revert","patch_id":1}
```

Preparation verifies the instruction boundary relative to the function start from the PE exception table or the start of a private executable allocation. The live image is identified by SHA-256 and RVA. Both application and rollback require `write:true`. Tadpole holds a process-wide debugger stop and verifies that every thread’s RIP is outside the target range. The result includes the verified bytes, page protection and debugger detachment. For `receipt.state=uncertain`, inspect the error and stop fields. The researcher must check return addresses, incoming branches from other ranges and ABI constraints. The plan lives in the current session. Applied bytes persist after the session ends until explicit rollback or process exit.

## Decompiling with Ghidra

The local worker assigns random UUIDs to new project files. This avoids
opening a listening socket to generate a file ID. Existing projects retain
their IDs. No inbound firewall permission is needed for decompilation.

Tadpole returns JSON. For a small DLL with a known export, omit the C file and read `result.code`. The project directory holds Ghidra's import, settings and temporary data. An inline-only failure includes up to 4 KiB of worker diagnostics. Use a new directory for the first request.

```powershell
tadpole decompile-file first.dll GateKitPluginInit --project-dir research/session/sdk
tadpole --candlekeep research/candlekeep.sqlite decompile-file first.dll GateKitPluginInit --project-dir research/session/sdk --reuse
```

Supply a new output path after the address to save the listing. Add `--inline` to also receive the same text in JSON. A file export reserves a new adjacent `.ghidra.log` and defaults to an adjacent `.ghidra-project` directory if you omit `--project-dir`. Existing exports are never replaced.

```powershell
tadpole decompile-file first.dll GateKitPluginInit research/session/init.c --project-dir research/session/sdk --reuse --inline
```

The equivalent session requests work through JSONL and the C ABI. Supply `"output":"research/session/init.c"` and `"inline":true` for both forms of output. Omitting `output` always returns the listing directly.

```jsonl
{"op":"candlekeep_open","path":"research/candlekeep.sqlite"}
{"op":"decompile","project_dir":"research/session/sdk","project":"tadpole","binary":"first.dll","address":"GateKitPluginInit","reuse":true}
```

For BG3, use the hexadecimal preferred address and a verified `--function-size` (`function_size` in JSON). Convert a live ASLR address with `function_at` or use `file_function_at` on the matching PE. A PE unwind range may cover only a fragment of a function. An initial import without a size requests full analysis. Reuse the project with `reuse:true` and request `reanalyze:true` without a size for full analysis on reuse. Full BG3 analysis exhausted a 2 GiB heap in earlier tests.

### Reading the annotations

For repeated catalog edits, save the initial decompilation once. Use a new
local file outside the checkout and keep the exact executable available.

```powershell
tadpole --candlekeep catalog.sqlite inspect-file bg3_dx11.exe 0x5889e0 --project-dir analysis --save-listing analysis/entry.json --view report
tadpole --candlekeep catalog.sqlite inspect-file bg3_dx11.exe 0x5889e0 --from-listing analysis/entry.json --view report
```

The saved listing contains the original C and typed references, including
addresses with no name yet. Refresh checks the PE digest, entry RVA and size,
reads the instructions again and applies the current catalog in one snapshot.
The warning identifies the saved C. Use only your own unchanged listings.
Refresh cannot detect edits to a Ghidra project. Run Ghidra again after
changing analysis, signatures or types. An existing output file is preserved.
In JSONL use `save_listing` or `from_listing` with `inspect_file`.

Each fresh decompilation checks the source SHA-256, project marker and imported program. With a read-only catalog, Tadpole also checks the PE image base and reads one fresh snapshot for the actual function entry, direct calls and global storage identified by Ghidra. The lookup requires the exact image digest and RVA. The entry receives its own comment even when its name token is unavailable. Comments include binding evidence for this location and the symbol's notes. Labels such as **Observed** and **Hypothesis** come from the author. Notes can concern another build. An exact address alone establishes neither behavior nor safe access. Ghidra reconstructs types and control flow.

Only a unique compatible name replaces an identifier. Functions accept `function`. Global storage accepts `global`, `data` or `vtable`. A table name identifies the table address alone. The `ck_` prefix, normalized separators and collision suffixes keep generated identifiers distinct. Indirect calls, unsupported storage and nearby addresses receive no inferred names. An ambiguous location keeps the original token and lists all candidates. The catalog overlay changes only the returned text. A later request sees committed edits on the same Ghidra project.

When a catalog match leaves the original identifier in place, `--view report` summarizes the reasons before the pseudocode. Counts group occurrences by RVA and role and exclude addresses without a match.

Inspect `result.candlekeep.symbols` for the entry, original tokens and UTF-8 byte offsets in the unannotated listing, emitted identifiers, statuses, full names, IDs, revisions, notes and matching bindings. `header_bytes` measures the added comments. A `markup_warning` indicates that only the entry could be checked. `unresolved` lists typed references with no catalog match, grouped by RVA and role with the original token offsets. Existing unnamed or ambiguous matches stay in `symbols`. A regular decompilation can return the original listing with `result.candlekeep_error`. Explicit save and refresh requests fail if annotation fails.

### Tools and integration test

`tadpole doctor` checks the adjacent `tools/jdk` and `tools/ghidra`. For separate installations, pass `--java PATH` to a JDK's `bin/java.exe` with adjacent `server/jvm.dll` and `--ghidra DIR` for Ghidra. The JSON fields are `java` and `installation`. A single-use Rust worker calls Ghidra through JNI. Keep `tadpole.exe` beside the calling Rust executable or `gatekit_tadpole.dll` for library use.

Set `GATEKIT_TADPOLE_TOOLS` to the extracted `tools` directory. The following test imports the SDK's first example without loading its DLL. It exercises targeted decompilation, full analysis, both output modes, a catalog rename and reuse without annotations.

```text
cargo build --locked -p first
cargo test --locked -p gatekit-tadpole --test cli ghidra -- --ignored
```

## Optional native coverage and Stalker

Only the DBI build requires the official Frida Core and Gum 17.9.5 Windows x86_64 devkits and libclang. Get both devkits from the [official Frida release](https://github.com/frida/frida/releases/tag/17.9.5). The Rust build helper checks the headers and libraries and sets the static CRT, linker and bindgen options for the Cargo child process. The C bindings use frida-sys 0.17.2. See the [developer build guide](../../scripts/README.md) for default paths.

```powershell
cargo run --locked -p gatekit-game --bin gatekit-tools-package -- --dbi-only build --release --devkit C:/tools/frida-core-17.9.5 --gum-devkit C:/tools/frida-gum-17.9.5 --lib-clang C:/tools/clang/native
# Find the binary at target/tadpole-sdk/release/tadpole.exe.
```

```jsonl
{"op":"attach","pid":1234}
{"op":"dbi_trace","mode":"coverage","module":"bg3_dx11.exe","functions":[5369900000,5369910000],"duration_ms":1000,"output":"research/session/control.jsonl"}
{"op":"dbi_trace","mode":"coverage","module":"bg3_dx11.exe","functions":[5369900000,5369910000],"duration_ms":1000,"output":"research/session/action.jsonl"}
{"op":"diff_traces","control":"research/session/control.jsonl","action":"research/session/action.jsonl","limit":30}
```

The example addresses are placeholders. Derive actual function addresses from `pe_functions` and the module base. Coverage installs up to 16,384 explicit function-entry hooks and counts calls with atomic Rust callbacks. Installation and removal of the entire hook set are non-atomic. The output reports errors and high-frequency functions whose hooks were disabled. `hot_limit:0` disables automatic removal of frequent hooks. Match the function set, scope and process between control and action windows. `diff_traces` ranks correlations by the share of observed events. Unequal durations and concurrent activity can distort the results.

`exec`, `block` and `call` use Gum Stalker for the selected thread IDs and, with `follow_new:true`, for new threads. **Stalker is experimental.** A thread that runs instrumented code and then blocks in a kernel wait can prevent complete unloading. This occurred both on the fixture and in BG3. Cancelling the controller’s wait cannot establish that the target was cleaned up. Native entry coverage and the hardware debugger were tested separately. The Stalker limitation remains. Always inspect `script_unloaded`, `session_detached` and `cleanup_errors`. This build has not established reliable hot detachment of Stalker across the entire game process.

The CLI and DLL embed the same Rust observer. Frida Core loads it locally for BG3 or the Tadpole fixture. The controller checks process creation time with the observer. A private 8 MiB shared queue carries JSON and binary batches. A full queue can drop batches, counted by the host separately from native admission. The compatibility field `session_detached` reports the matching Frida unload notification. `script_unloaded` also requires successful observer teardown. A retained observer prevents a second observation until process exit. In call mode the first event can be a return. Compare the signed depth change across a matched call and return. Absolute depth depends on where tracing started.

**Use one Tadpole build per target process.** Switching DBI versions in a running target remains unverified. A DX11 session stopped responding during a mixed-version test. The cause is unknown. If readiness, the final record or cleanup is missing, stop the series and preserve the partial trace. Start a fresh target process before changing builds or resuming after uncertain teardown. Recheck the process identity, thread IDs and addresses before tracing again.

DBI JSONL files contain metadata, thread, batch and count events, a remote completion record and a host cleanup summary. Stalker uses a Rust-generated native `onEvent` producer and one SPSC ring buffer per thread. Counters track eligible events, published events, overflow, admission limits, reentrant events, consumed events and host drops. `native.accounted` checks the balances. The host validates binary batches and converts them to JSONL with exact addresses. Up to 256 rings are available with 16,384 entries each by default. `native_capacity` accepts powers of two from 256 to 65,536. The total `native_buffer_bytes` budget defaults to 64 MiB and ranges from 1 to 256 MiB. The counters cover accepted callbacks in the declared scope. They cannot establish that all instructions were instrumented. As a result, `complete:false` remains even with `accounted:true`. The selected threads, observation window and event cap bound the trace. It cannot represent every thread’s entire history. Run the native debugger and DBI sequentially.

## Rust API and tests

```rust,no_run
use gatekit_tadpole::{memory::Process, analysis::disassemble};
let process = Process::open(1234, false)?;
let module = process.modules()?.remove(0);
let bytes = process.read(module.base, 64)?;
let instructions = disassemble(&bytes, module.base);
# Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
```

`protocol::Session::execute(Value)` exposes the entire JSON API directly. The other modules export typed operations. The native backend supports Windows AMD64. It rejects active hardware breakpoints or TF state owned by another debugger. For `watch` and `watch_start`, the `also` field adds up to three addresses to the primary watchpoint. Repeat `--also ADDRESS:SIZE[:rw]` in the CLI. Each hit includes `watch_slots` listing the triggered slots and bytes read. A condition on the watched field’s value is available for a single address.

```powershell
cargo test --locked --offline -p gatekit-tadpole
cargo clippy --locked --offline -p gatekit-tadpole --all-targets --no-deps -- -D warnings
# Optionally use an installed NASM to test assembly, labels, ORG and execution in a private allocation.
$env:TADPOLE_NASM='C:/tools/nasm.exe'
cargo test --locked --offline -p gatekit-tadpole --test cli external_nasm_labels_origin_and_native_execution -- --ignored
# Test DBI exec, block and call events and control/action runs with native counters.
cargo run --locked -p gatekit-game --bin gatekit-tools-package -- --dbi-only test
# Run full DBI lint checks in a separate target/tadpole-sdk-lint directory.
cargo run --locked -p gatekit-game --bin gatekit-tools-package -- --dbi-only lint
```

The main tests use a separate controlled process. They cover actual hardware watch hits, reads, writes, protection, freeze cleanup, repeated attachment and detachment, cancellation, stack capture, capture tampering, typed scan generations, layout persistence, TF during a Windows wait and subsequent process wake-up. The report includes BG3 checks and Ghidra results. A static difference or symbol name alone cannot establish what an operation means in the game.

## Session ABI

[include/tadpole.h](include/tadpole.h) describes ABI v1 for `gatekit_tadpole.dll`. It provides an opaque session, a UTF-8 JSON request and a response buffer that the caller releases with `tadpole_buffer_free`. A session serializes calls and joins its workers when freed. In the DBI-enabled DLL the Frida runtime remains active until process exit. Keep this DLL loaded and avoid calling `FreeLibrary` on it before the calling process exits. The native-only DLL omits the Frida runtime.

Native clients can call `tadpole_session_new`, send JSON to `tadpole_request` and release the returned buffer with `tadpole_buffer_free`. For background observation, use `watch_start`, `job_status`, `job_result` and `job_cancel`. Match the `id` and check the operation result after completion.

## Preserving evidence and full contexts

`context TID` with `--pid` returns integer registers, XMM0 through XMM15 as little-endian hexadecimal, MXCSR and raw x87 slots, control and status. Hardware hits include the same fields. This capture omits upper YMM/ZMM lanes and extended XSTATE. Account for TOP and tag information when interpreting x87.

```powershell
tadpole signature '48 8b 05 10 00 00 00 e8 01 00 00 00 c3'
tadpole evidence-manifest research/session research/session/integrity.json control.json action.json function.c --max-bytes 1073741824
tadpole evidence-verify research/session research/session/integrity.json --max-bytes 1073741824
```

The manifest contains only explicitly selected files and portable relative paths. Tadpole rejects duplicates, `..` traversal, paths that escape the root through junctions or symlinks, and requests that exceed the budget. SHA-256 detects changes relative to the manifest. Obtain the manifest itself from a trusted source. A missing file or inaccessible path returns an error. Changed bytes produce `valid:false` with a list of mismatches.
