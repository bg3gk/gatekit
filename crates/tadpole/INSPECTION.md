# Reading a BG3 function with Tadpole

Locate branches in the named body of the [combined view](README.md#inspect-a-function). Keep the instructions beside it for arithmetic, operand widths and observation points. For agents, take the named body, selected accesses and calls from JSON first. Fetch the supporting notes and the relevant instructions before deciding what to observe. An agent that only needs the offset of a verified operand can use `code:false`.

## What the views mean

Tadpole invokes the Ghidra decompiler through JNI in an external worker. [DecompiledFunction.getC](https://ghidra.re/ghidra_docs/api/ghidra/app/decompiler/DecompiledFunction.html) supplies reconstructed C-like text. [DecompileResults](https://ghidra.re/ghidra_docs/api/ghidra/app/decompiler/DecompileResults.html) supplies the token tree. Tadpole aligns typed spans with the actual text. Only an exact image hash, RVA, compatible kind and unambiguous binding qualify for a name. Original spellings and notes are retained. A confirmed address can carry a tentative author note.

This output cannot recover the source language, original variable declarations, ownership or lifetimes. A faithful Rust implementation needs separate evidence for object identity, layout, aliasing and valid access phases. The Rust-style view therefore projects only explicit memory effects and widths. It does not infer control flow or a callable interface. Both it and the fields table derive from the same decoded operands.

## Check a timeline dispatch

On Steam 27290467 DX11 use `inspect-file` at RVA `0x75a780` with the
catalog. At catalog revision 1369 the 65-byte entry resolves to
`ck:157` (`ecl::TimelineSystem::RegisteredUpdate`). The note at revision
708 identifies the client world as the second argument. Compare the
load at `+0x210` with the address calculations at `+0x198` and `+0x308`.
The call at RVA `0x75a7b7` passes the resulting stack record to
`0x1d3ff10`. The two functions have different second arguments.

Inspect the callee separately before identifying a field. Its
`[rbp+0xa8]` operand at RVA `0x1d4062c` is an eight-byte store. It
cannot validate a four-byte load at the same offset in a preview
component. The wrapper alone establishes no visibility rule.

## Reproduce

Use the Steam 27290467 DX11 executable with SHA-256 `96c77045bd06acf4821a0e3c7a44938b51adba19b41d696289693878177c2791`. Use the reviewed Candlekeep startup and runtime records. Check `ck:102` revision 496 at 0x5889E0. Build the release CLI and `inspection_study` example from the Tadpole crate with the locked Rust toolchain. Place the example beside the matching CLI and bundled Ghidra 12.2 and JDK 25. Start with a private empty project directory.

~~~text
tadpole --candlekeep catalog.sqlite inspect-file bg3_dx11.exe 0x5889e0 --project-dir analysis --xrefs
inspection_study --image bg3_dx11.exe --catalog catalog.sqlite --project-dir analysis --repeats 3 0x3ac8210 0x3d01a10 0x5889e0
~~~

For structured output, select the body using the byte offset in `candlekeep.header_bytes` and retain the metadata separately.

## Check the interpretation

Three separate agent reads used the same seven questions about two functions with no other information. One had only Ghidra C, one only assembly and one both. Check the answers against the byte ranges above. This is a small diagnostic with one read per condition. It cannot rank human reading speed or general model accuracy.

* At 0x3AC8210 all three recovered the zero-request fallback to the limit and the minimum for a nonzero request. Request, cap and effective rate are two-byte fields at +0x14C, +0x150 and +0x14E. The interval is eight bytes at +0xE8. C expresses the cap and interval through scaled pointer arithmetic. Only the instruction-bearing views located both stores at 0x3AC826C and 0x3AC8299. The first stores zero.
* At 0x3D01A10 all three found mask 7 for a zero high byte and the method at +0x2A0. All found a four-byte field at +0x0C reset on a nonzero reply. The C-only read described a float with integer conversion. Instructions at 0x3D01A63 through 0x3D01A68 load, increment and store EAX directly. At 0x3D01A96 the comparison with six precedes a signed `jle`. Both reads with instructions identified the integer arithmetic and comparison RVA. None treated the listing as evidence of execution.

## Independent interface checks

The [ABI test](tests/inspection_abi.rs) uses the published exports in a real Windows DLL, opened by canonical path. Set `GATEKIT_INSPECTION_TOOLS`, `GATEKIT_INSPECTION_CATALOG`, `GATEKIT_INSPECTION_IMAGE`, `GATEKIT_INSPECTION_PROJECT` and `GATEKIT_INSPECTION_RVA` to the package directory, read-only database, image, project root and `0x5889e0`. Run `cargo test --release --locked -p gatekit-tadpole --test inspection_abi -- --ignored --nocapture`. The request returned 13,279 UTF-8 bytes including eight symbol groups in 6.787 s using the existing import. No listing file was requested. The standalone CLI returned 1,136 machine bytes, 129 explicit memory accesses and 40 call sites. Use the [Developer guide](../host/DEVELOPER.md#investigate-one-transition) to compare a live event with its control.

### Live observations

Use `watch` or `breakpoint` to test execution. Distinguish a post-access data hit from a pre-execution instruction hit. Record the process lifetime and coverage, and check unwinding, register restoration and detachment.
