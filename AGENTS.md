# GateKit engineering rules

## Write for the current architecture

Every contributor and agent must read this section before starting or
resuming work, including after context compaction. Read the overview and
relevant sections of [the architecture](design/architecture.md).

Keep individual mods' settings and shortcuts in their own projects.
Shared GPUI integration belongs to the future
[Mod Configuration Menu](TODO.md#mod-configuration-menu).

Design for current requirements. Replace retired interfaces directly and
remove obsolete branches, tests, fixtures, generated output and historical
comparisons. Preserve user data, regression fixtures, machine code, build
identities, access conditions, limits and supporting evidence.

## Architecture and design

- Keep GateKit-owned formats and schemas unversioned until the next
  release is actually published on GitHub. Assign their first versions
  at publication. Replace drafts directly without migrations or fallback
  readers. Preserve user data. Keep required external format fields,
  package versions, binary ABI safety checks and build identities.
- Follow the agreed architecture. Propose better alternatives with their
  benefits, trade-offs and affected components. Obtain explicit user approval
  before changing or deviating from a decision. Update the design with each
  approved change. Decide routine implementation details independently.
- Weigh correctness, performance, reliability, maintenance and transition
  cost. Reuse working mechanisms and keep one source per fact.
- Avoid bureaucracy in code and process. Every abstraction, restriction,
  check, approval and required artifact must solve a concrete problem.
  Weigh their combined cost against the benefit. Remove redundant work,
  automate recurring checks and leave room for quick experiments and
  different approaches. Challenge rules that waste time or limit useful
  alternatives and propose simpler ones.
- Keep experiments and private typed operations local. Generate shared
  bindings and metadata from exported contracts when sharing is useful.

## Code and contracts

- Write all first-party executable code in Rust, including guests, mods,
  UI, localization, tools, builds, generators, examples, tests and embedded
  code. Keep data declarative. Remove superseded runtimes and scripts.
  Each non-Rust bridge needs explicit user approval to add or retain.
  Describe the boundary, why Rust is insufficient and how scope is limited.
  Preserve unmodified dependencies, required notices and game resources.
- Pin stable toolchains and dependencies. Verify external inputs. Maintain
  a stable, versioned, language-neutral ABI with declarative headers. Keep
  Manager self-contained inside or outside the game folder. Developer
  tools remain optional.
- Explicit installation, deployment or enablement establishes intent.
  Prevent data loss, unsafe extraction, accidental replacement and corrupt
  downloads. Do not add signatures, ownership proofs, repeated hash
  approvals or other trust workflows unless requested.
- Find the engine's own command, events and result for each operation,
  including in test tools. Trigger the action through a verified engine
  path and observe the engine's response. Key bindings can change. Use
  synthetic input only to test input handling itself. A posted key or
  click proves neither that the engine accepted the action nor that it
  completed. Verify the target, generation, lifecycle phase and outcome.
  If a command or signal is missing, research it. Never infer completion
  from delays, frame counts, polling, retries or timeouts. Where required,
  check authoritative state or completion with bounded, non-blocking work.
  Never block the game or presentation thread waiting for progress.
- Report unavailable operations or unknown outcomes when evidence is
  insufficient. Update contracts and test missing, delayed and stale
  notifications. Do not ship heuristic workarounds.

## Repository content

Keep GateKit rules and guides independent of individual mods. Give each
example one purpose, state its inputs and use self-contained sample data.
Keep product-specific instructions in the project that owns them.

Write in English using game terminology. Preserve localization resources.
Explain non-obvious constraints once. Omit private references, machine
paths, session notes and development history. Use native editing and
search tools. Do not create disposable scripts.

## BG3 research

- Choose a separate research directory outside the checkout and distributions
  for projects, working notes, runs, captures and archives. Keep private
  artifacts and investigation history out of product code and guides.
- When memory or machine code can answer a question, check
  [Candlekeep](crates/candlekeep/README.md) first and use
  [Tadpole](crates/tadpole/README.md) by default. Limit observations to
  the relevant image or session.
- For functions, also read annotated pseudocode with
  [inspect-file](crates/tadpole/README.md#inspect-a-function). Match image
  SHA-256 and RVA, check catalog revision and compare important branches
  and fields with disassembly and runtime observations. Identify missing
  annotations and consult matching entries directly. Treat reconstructed
  types and control flow as hypotheses. A location alone proves neither
  safe access nor gameplay meaning.
- Record reusable verified findings, including those from routine tests,
  without separate approval. Coordinate one database writer. Follow the
  [note format](design/architecture.md#recording-a-finding), include build,
  renderer, evidence and limits, verify saved entries and report their IDs.
- Before retiring any source of BG3 knowledge, complete
  [evidence reconciliation](design/architecture.md#one-knowledge-store).
  Preserve unresolved evidence wherever it resides.

## Isolation and verification

- Keep all mutable profile reads and writes inside the selected folder on
  any supported volume. Use physical paths. Never substitute drives or
  profiles, change parent permissions or scatter state across Windows,
  store or game directories. Share only verified immutable resources.
- Reuse a few named test profiles. Keep builds disposable. Measure allocated
  space including ignored files and shared links. Bound caches, logs and
  captures. Verify ownership, paths, links and active writers before cleanup.
- Coordinate edits, preserve unrelated work and record reproducible
  checkpoints. Verify behavior at its actual boundary. Distinguish live
  results, fixtures, untested cases and unsupported behavior. Fix root
  causes and add regression tests. Never publish without approval.
