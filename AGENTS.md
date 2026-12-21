# GateKit engineering rules

Build a simple, flexible Baldur's Gate 3 ecosystem that serves players,
mod authors and researchers across diverse workflows.

Before starting or resuming work, including after context compaction, read
these rules, the [architecture overview](design/architecture.md) and the
sections relevant to your task.

## Architecture and design

- Favor results and freedom to experiment. Every abstraction, restriction,
  procedure, approval, check, test or required artifact must solve a real problem.
  Weigh their combined cost. Remove redundant work, automate recurring
  checks and challenge rules that obstruct useful alternatives.
- Follow agreed decisions. Propose simpler or better designs, explaining
  benefits, trade-offs and affected components. Get explicit user approval
  before changing or departing from a decision. Update the design accordingly.
  Decide routine details independently.
- Design for current needs. Balance correctness, performance, reliability,
  maintenance and transition cost. Reuse working mechanisms and keep one
  source per fact.
- Replace retired interfaces directly. Remove obsolete branches, tests,
  fixtures, generated output and historical comparisons. Preserve user data,
  regression fixtures, machine code, build identities, access conditions,
  limits and supporting evidence.

## Code and contracts

- Write all first-party executable code in Rust, including embedded code,
  guests, mods, UI, localization, tools, builds, generators, examples and
  tests. Keep data declarative. Remove superseded runtimes and scripts.
  Adding or retaining any non-Rust bridge requires explicit user approval.
  Explain why Rust falls short and how the bridge is limited.
  Preserve unmodified dependencies, required notices and game resources.
- Pin stable toolchains and dependencies. Verify external inputs. Keep
  Manager self-contained inside or outside the game folder and developer
  tools optional.
- Keep GateKit formats and schemas unversioned until the first stable
  release is published. Assign first versions then. Replace drafts directly
  without migrations or fallback readers. Retain required external fields
  and package versions. Keep a stable, versioned, language-neutral ABI with
  declarative headers and binary safety checks.
- Keep experiments and private typed operations local. Generate shared
  bindings and metadata from exported contracts when useful.
- Research may use temporary triggers, synthetic input and indirect
  observations. Key bindings can change. Verify effects independently and
  document uncertainty.
- Bind each production operation to verified engine commands, events and
  results. Check target, generation, lifecycle phase and outcome. Research
  missing commands or signals. Never ship experimental shortcuts or
  heuristic workarounds.
- Never infer completion from delays, frame counts, polling, retries or
  timeouts. Use bounded, non-blocking checks of authoritative state or
  completion as needed. Never block game or presentation threads waiting
  for progress.
- Report unavailable operations or unknown outcomes when evidence falls
  short. Update contracts and test missing, delayed and stale notifications.

## Data safety and isolation

- Explicit installation, deployment or enablement establishes intent.
  Prevent data loss, unsafe extraction, accidental replacement and corrupt
  downloads. Add no signatures, ownership proofs, repeated hash approvals
  or other trust workflows unless requested.
- Use physical paths. Confine mutable profile reads and writes to the selected
  folder on any supported volume. Never substitute drives or profiles, change parent
  permissions or scatter state across Windows, store or game directories.
  Share only verified immutable resources.
- Reuse a few named test profiles. Keep builds disposable. Measure allocated
  space including ignored files and shared links. Bound caches, logs and
  captures. Check ownership, paths, links and active writers before cleanup.

## Repository content

- Keep GateKit rules and guides mod-independent. Keep product instructions,
  mod settings and shortcuts in their own projects. Reserve shared GPUI
  integration for the future Mod Configuration Menu.
- Write in English using game terminology. Preserve localization resources.
  Explain non-obvious constraints once. Give each example one purpose,
  explicit inputs and self-contained sample data.
- Omit private references, machine paths, session notes and development
  history. Use native editing and search tools. No disposable scripts.

## Required skills

### Code review

Use [code-review](.agents/skills/code-review/SKILL.md) for code reviews and
before publishing GateKit. Review the actual release candidate and recheck
affected conclusions after changes. Review grants no authority to publish
or change the design.

### BG3 research

- Follow [bg3-research](.agents/skills/bg3-research/SKILL.md) on explicit
  invocation, for BG3 machine code coverage or whenever any subtask requires
  new game knowledge, including development, debugging and tests. Require
  the same of subagents.
- Keep research projects, notes, runs, captures and archives outside the
  checkout and distributions in a separate directory. Exclude private
  artifacts and investigation history from product code and guides.
- Record reusable verified findings from any work, including routine tests,
  in Candlekeep without further approval. Coordinate one writer. Follow the
  [note format](design/architecture.md#recording-a-finding), include build,
  renderer, evidence and limits, verify entries and report their IDs.
- [Reconcile evidence](design/architecture.md#one-knowledge-store) before
  retiring any BG3 knowledge source. Preserve unresolved evidence everywhere.

## Verification and publication

Coordinate edits, preserve unrelated work and record reproducible checkpoints.
Verify behavior at its actual boundary. Distinguish live results, fixtures,
untested cases and unsupported behavior. Fix root causes and add regression
tests. Never publish without approval.
