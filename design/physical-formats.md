# Physical formats

The [architecture](architecture.md) defines identity, order, ownership and
lifetime. Keep GateKit formats unversioned until the first stable release
is published. Do not emit draft version numbers or support earlier drafts.
Retain mandatory ZIP and LSPK fields. Validate lengths and arithmetic
before allocation, conversion or access. Enforce actual output budgets
while decoding. Record content digests independently of the final file
digest. Never embed a digest in its own input.

## Packages

A GKM is one single-disk ZIP with one final central directory. Local
headers start at zero or after a 40-byte LSPK v18 header when projecting
native content. All outer offsets are absolute from file start. Compute
positions before writing. Locate the directory from the end records,
validate its count, extent and unique entries, and reconcile local
headers, CRC32, sizes, methods and names. Write sizes and CRC in headers
without data descriptors. Reject ambiguous layouts and unsafe paths.

Use ZIP64 at each corresponding 0xffff or 0xffffffff sentinel, including
equality. Set version needed to 45 for ZIP64. Extra field 0x0001 contains
only substituted little-endian u64 values in uncompressed size, stored
size, local header offset order. Omit the offset in local headers. Write
ZIP64 EOCD and locator before classic EOCD when required.

Generate manifest.toml and index.cbor from the project. Keep service
members out of the engine namespace. Distinguish ZIP names, resource roles
and full game paths. Use Store for shared byte ranges. Small independent
members without direct mapping may use Store or Deflate. Do not require
64 KiB alignment. Range APIs take u64 offset and length. Check offset
against source size before checking length against size minus offset.

### Native projection

Use little-endian LSPK v18. The table offset at +8 (u64) and size at +16
(u32) identify exactly the Store body of index.lspk. Flags at +20 and
priority at +21 are bytes. Part count at +38 is u16 one. Select flags by
verified consumer route, including flag 2 for direct Bink playback.
Validate physical availability and retain the backing generation for the
consumer's lifetime.

The table has u32 count and u32 packed length followed by an LZ4 block
expanding to exactly count × 272 bytes. Cap both the stored table including
its prefix and the decoded rows at 64 MiB each. Allow 1 through 246,723
rows under this reader policy.

| Row offset | Meaning |
| --- | --- |
| 0 | Unambiguous UTF-8 path of at most 255 bytes and NUL in 256 bytes |
| 256 | u48 absolute offset excluding deletion marker 0xbeefdeadbeef |
| 262 | Part byte zero |
| 263 | Flags byte |
| 264 | u32 stored size |
| 268 | u32 original size, zero for direct Store |

ZIP64 does not widen native fields. Match each projected row to its
declared path, role and precise half-open interval in the intended Store
body. Reject unexpected aliases, overlaps, references into headers,
tables or service members, and mismatched lengths or methods.

The sole nesting exception is one unchanged content.pak in Store. Verify
the complete single-part non-solid v18 package and its internal ranges
first. Add the body base to each offset with checked arithmetic. Recheck
representation, reserved values, boundaries and overlaps. Reversing this
translation must recover the entire original row including its method.
Reject direct projection of solid or multipart input. Preserve originals
and report the cost of any separately supported rebuild.

## Storage

Write one binary ScratchBuffer field Payload in region GateKit of
Globals.lsf inside the LSV. GKSV uses little-endian integers outside
CBOR.

| Byte offset | Value |
| --- | --- |
| 0 | ASCII GKSV |
| 4 | Four reserved zero bytes |
| 8 | u64 total bytes including trailer |
| 16 | u64 snapshot byte length |
| 24 | u32 frame count |
| 28 | Exactly the declared snapshot bytes |
| After snapshot | Exactly the declared number of consecutive frames |
| Total minus 32 | Raw SHA-256 of all preceding envelope bytes |

Each frame begins with its total u64 length including header and a u32
metadata length, followed by metadata and raw owner bytes. Require unique
(owner, key) pairs. Metadata contains owner, key, visibility, schema_id,
schema_digest, encoding, length and sha256, the lowercase hexadecimal
SHA-256 of the owner bytes. Preserve complete unknown frames byte for byte.

Use deterministic CBOR for snapshot, metadata and resource operations.
Use definite lengths, shortest number and length encodings, and text map
keys ordered by encoded length then encoded bytes. Reject duplicate keys.
Owner bytes follow their own encoding.

Capture actual activation separately from records, including ordered native
modules and packages, versions, fingerprints, options, decision inputs and
results, schemas, image and build. Exclude local paths, package bodies and
personal Profile and Campaign data. Follow [storage limits](../crates/host/STORAGE.md).
Check magic, reserved bytes, sizes, budgets, integrity, frame boundaries, uniqueness and
known schemas. Distinguish absent, unsupported and corrupt data. Preserve
the source on failure and prevent automatic reset.

Bind the visitor to the slot and world generation. Protect the previous
revision through verification of the newly published archive and its
contents. Visitor return alone cannot commit a save. A derived external
index may use the final LSV digest after publication.

## Resources and Prepare

Encode operations with explicit action and type tags, record and schema
IDs, path segments, original value where applicable, build identity and
ordinal within that build. Preserve omission, reset, deletion and explicit
values including false, zero and empty strings. Resolve self-referential
Stats using against the previous definition. Track other parents as
dependencies and invalidate affected descendants. Reapply a decision
only on a unique match of field, contributors and value semantics across
builds. Ordinals are local to a build.

Validate declared reads, imports and dependency graph before execution.
Reject cycles. Bound compilation, memory, fuel, inputs and outputs per
guest and across the graph. Execute isolated Rust Wasm guests in dependency
order. Contributions retain the owner's position in content order.

Compute SHA-256 over an ordered sequence of fields each prefixed by its
u64 little-endian byte length. Include contract and schema digests, input
and guest digests, order, choices, variant and target build. Exclude clocks
and temporary paths. Validate all references, formats, sizes and integrity
before publication. Recheck generation and key under the exclusive lease.
Publish an immutable group by atomically replacing one reference on the
destination volume through Manager's recoverable transaction. Verify
routing and consumer adoption independently of publication.
