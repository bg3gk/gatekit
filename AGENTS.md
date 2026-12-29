# GateKit engineering rules

Build a simple, flexible Baldur's Gate 3 ecosystem that serves players,
mod authors and researchers across diverse workflows.

Before starting or resuming work, including after context compaction, read
these rules, the [architecture overview](design/architecture.md) and the
sections relevant to your task.

## Game context

Across all GateKit and BG3 work, including every skill and delegated task,
establish game context before choosing how to perform, implement, test or
review any game operation. Apply this rule again whenever a new operation
arises, even as a prerequisite for another task.

- Consult [bg3.wiki](https://bg3.wiki/), relevant unpacked game files and
  other reliable online sources. Cross-check player-facing behavior against
  the target build and active overrides. Follow links between NPCs, items,
  templates, dialogue, timelines, scripts and flags as relevant. Reuse
  prior source checks while their scope and conditions still match.
- Identify the target, normal interaction, prerequisites, side effects and
  observable outcome. Compare ways to reach it before choosing the simplest
  reliable route. Verify it in the intended setting.
- Treat source descriptions as leads for runtime behavior. If sources are
  missing or disagree, use the remaining evidence, flag material gaps and
  [investigate](#bg3-research) uncertain steps before relying on them.

> **Example — changing a character's appearance outside camp.**
> One possible investigation starts with the Magic Mirror. Check who can
> use it and under what conditions → locate its template in the game files
> → test whether a nearby copy works or trace the interaction to see if
> it can be invoked directly → verify that the intended character's
> appearance changes and persists.

## Working with a running game

Start with [InAPI](sdk/INAPI.md) for programmatic reads, subscriptions
and actions. Check local control and execution phase. Use Vulkan by default
and group DX11 checks at the end.

Prefer semantic InAPI actions. Use [InAPI Input](sdk/INAPI.md#check-the-input-recipient)
to reproduce player input while discovering how an action works or when
input itself is under study. Check current bindings and the recipient.
Keep input simulation out of semantic commands.

Subscribe before acting, dispatch once and confirm the effect on the same
target with a separate read. Release readers and temporary rules.
Use screenshots only to verify visuals or document a gap. If a read,
signal or action is missing, follow [BG3 research](#bg3-research).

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
  maintenance and transition cost. Reuse working mechanisms.
- Replace retired interfaces directly. Remove obsolete branches, tests,
  fixtures, generated output and historical comparisons. Preserve user data,
  regression fixtures, machine code, build identities, access conditions,
  limits and supporting evidence.

### Shared improvements

Agents can suggest improvements to InAPI (including Input), Tadpole and
Candlekeep in the usual handoff. Describe the task, friction and expected
gain. Weigh ease of use, speed, reliability and reuse across mods against
maintenance. Prefer extending existing mechanisms.

Evaluate suggestions during the work or at handoff. Implement and verify
worthwhile changes without asking again. Briefly report the benefit and
checks, or explain why a suggestion was declined.

If the improvement needs a substantial investigation of its own or would
displace the main goal, record it as a separate task and continue the main
work. Flag any blocked requirement explicitly.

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

- Reserve `LICENSE` for the project. List dependencies, licenses and links
  where available in one `THIRD_PARTY.md` per project or distribution,
  appending required notices once when packaging.
- Keep GateKit rules and guides mod-independent. Keep product instructions,
  mod settings and shortcuts in their own projects. Reserve shared GPUI
  integration for the future Mod Configuration Menu.
- Write in English using game terminology. Preserve localization resources.
  Give each example one purpose,
  explicit inputs and self-contained sample data.
- Keep documentation concise and current. Explain each fact once at its source
  and link to it. Update or remove obsolete guidance when behavior changes.
  Keep plans and development history out of usage guides and API references.
- Omit private references, machine paths, session notes and development
  history. Use native editing and search tools. No disposable scripts.

## Required skills

### Coordination

Use [gatekit-coordinate](.agents/skills/gatekit-coordinate/SKILL.md) when
starting a GateKit or BG3 mod initiative on explicit request or when major
work spans sessions whose results determine the next steps. Resume existing
coordination where it left off. Never start it mid-task or in a delegated session.

### Code review

Offer [code-review](.agents/skills/code-review/SKILL.md) when changes are
ready for review, including before publication. Never start or delegate
it automatically. Run it only when the user explicitly invokes the skill
or explicitly accepts the session's offer for that scope. Approval to
implement, verify or publish changes does not authorize a code review.

### BG3 research

- Apply the [InAPI design check](.agents/skills/bg3-research/SKILL.md#before-changing-inapi)
  before adding or changing an InAPI capability.
- Follow [bg3-research](.agents/skills/bg3-research/SKILL.md) on explicit
  invocation, for BG3 machine code coverage or whenever any subtask requires
  new game knowledge, including development, debugging and tests. Require
  the same of subagents.
- Keep research projects, notes, runs, captures and archives outside the
  checkout and distributions in a separate directory.
- Record reusable verified findings from any work, including routine tests,
  in Candlekeep without further approval. Coordinate one writer. Follow the
  [note format](design/evidence.md#recording-a-finding), include build,
  renderer, evidence and limits, verify entries and report their IDs.
- [Reconcile evidence](design/evidence.md#one-knowledge-store) before
  retiring any BG3 knowledge source. Preserve unresolved evidence everywhere.

## Verification and publication

Coordinate edits, preserve unrelated work and record reproducible checkpoints.
Verify behavior at its actual boundary. Distinguish live results, fixtures,
untested cases and unsupported behavior. Fix root causes and add regression
tests. Never publish without approval.

After major releases, remove merged feature and temporary release branches
locally and on the remote after verifying their tips against the release.
Keep active work, unpublished changes, deployment branches and tags.
