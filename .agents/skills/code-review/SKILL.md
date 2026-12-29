---
name: code-review
description: Review GateKit changes, the workspace or a release candidate only when the user explicitly invokes this skill or explicitly accepts the session's offer. Never start automatically.
---

# Review GateKit

Follow the [invocation rule](../../../AGENTS.md#code-review). Without
explicit consent, limit yourself to offering a review when the work is
ready. A mention of the skill or a request to edit it is not an invocation.

Read [the project rules](../../../AGENTS.md) and the relevant parts of
[the architecture](../../../design/architecture.md). Start with the task a
player, mod author or BG3 researcher needs to complete. Follow it through the
actual code and its consumers. Leave fixes, design changes
and publication to separately authorized work.

## Establish the scope

- **Changes** — identify the requested diff, including relevant untracked files
  for a working tree review. Check callers and tests outside the diff. Separate
  regressions introduced here from pre-existing problems.
- **Release** — identify the last published version on this release line and
  the exact candidate, including any local changes used in the build. Review
  the entire interval and affected deliverables. If there is no prior release,
  review the initial shipping scope. Report an unknown baseline as a gap.
- **Full audit** — map the requested workspace by user workflows, shared
  contracts and independently shipped targets. Report uncovered areas.

When independent reviewers are authorized and useful, give each a distinct
question, requirements, revision and scope. Let them reach their own conclusions.
Recheck their evidence and merge duplicate reports by root cause.

## Check code quality and maintainability

Look for concrete maintenance costs even when behavior is correct.

- Find dead code, unreachable branches, obsolete compatibility paths, unused
  dependencies and stale tests or fixtures. Before recommending removal, check
  supported builds, external consumers, generated uses and regression coverage.
- Look for duplicated rules or data that must change together. Prefer one
  source of truth. Keep similar code separate when it changes independently.
- Check whether names, function and module boundaries, nesting and control
  flow make it easy to follow a task and see what a change would affect.
  Point to the specific confusion or risk a local refactor would resolve.

Prefer the smallest change that solves the problem. Challenge speculative
features, extra layers, configuration and generic abstractions in both the
code and your own recommendations. Weigh what each proposal simplifies
against what it adds. Leave clear, working code alone when there is no
demonstrable gain.

## Challenge the architecture

Treat the design as the current agreement and a hypothesis about what works.
Check both whether the implementation follows it and whether the design itself
keeps GateKit simple, flexible and useful across different BG3 workflows.
Distinguish a future design target from a promise made by this release.

Challenge unnecessary process as carefully as unnecessary code. What risk
does each restriction, approval, report or test address? What would removing
it miss? Consider the combined cost to users and contributors, including
lost freedom to experiment. Recommend removing, combining or automating
redundant steps. Before asking for another test, identify a failure that
existing coverage would miss. Keep verification proportional to the risk.

When a boundary makes a real task harder, explicitly consider removing,
merging, splitting or rewriting entire crates, even if that overturns a core
decision. Apply the same test to keeping the current design, a smaller fix
and a radical alternative. If the strongest option requires changing the
architecture, propose it explicitly, regardless of the scale of the change.

Explain each proposal in plain language, using the user's language throughout.

1. Who is trying to do what? Show the steps today and what would change.
   Point to evidence of the friction or limitation.
2. Which responsibilities, dependencies or shipped files would move or
   disappear? What gets easier, what gets harder and for whom?
3. Compare the benefits, risks and transition cost. Account for affected
   profiles, saves, mod compatibility, evidence and independent builds.
4. Recommend an option and a concrete test that could change the recommendation.
   State the decision needed from the user. Wait for explicit approval before
   deviating from the design and update it with any approved implementation.

For example, before proposing to fold Manager into Desktop, trace a mod author
running the CLI on a machine without desktop build dependencies. Would the
merge remove duplicated work? Would it pull the UI into the CLI or Workbench?
Compare an internal module change and check the dependency graphs and actual
builds. Fewer crates alone do not establish a simpler workflow.

## Verify the relevant risks

- Trace the successful path and a realistic failure, cancellation or retry.
  Check profile isolation, recovery after interruption, archive paths and
  preservation of user data where applicable.
- For Rust, follow ownership through errors, drops and partial initialization.
  Check the cost and purpose of copies and abstractions before suggesting removal.
  Check unsafe assumptions at callers, ABI layout and unwinding, callback
  lifetime, thread affinity and locks across calls. Check work on game and
  presentation threads. Require measurements for performance claims.
- For engine effects, verify target identity, generation, lifecycle and
  authoritative completion. Look for missing, stale or delayed events.
  Use [bg3-research](../bg3-research/SKILL.md) when new game knowledge is needed.
- Check whether tests would catch the failure at the affected boundary. Use
  the [workspace test instructions](../../../README.md#research-and-rust-api)
  and focused checks appropriate to the change. Distinguish fixtures from live
  behavior. Explain any material gaps.

For release reviews, follow the [build and verification guide](../../../scripts/README.md)
for the shipped [deliverables](../../../design/architecture.md#deliverables).
Match artifacts and checksums to the reviewed candidate. Check extracted
Manager operation without developer tools, example builds against the packaged
SDK, Tools installation, included notices and unintended dependencies as
applicable. Recheck affected tests and artifacts after fixes.

During review and after separately authorized fixes, read the affected guides,
API hints and examples as a user would. Apply the [repository content rules](../../../AGENTS.md#repository-content).
Check that instructions match actual behavior, are concise and easy to find,
and contain no repeated or outdated advice. Follow affected links and verify
the examples.

## Report the decision

Lead with confirmed problems in order of impact. For each, give a file and
line, triggering conditions, observable consequence, evidence, suggested fix
and a regression check. Test the strongest alternative explanation against
callers, guards and build settings. Omit unsupported warnings and style
preferences. For maintenance suggestions, show the cost to contributors
and how to verify that behavior stays intact. Keep these separate from defects.
Explain technical terms through their effect on the user.

For releases, say whether the candidate is ready, blocked by a demonstrated
problem, or still missing essential verification. Identify the revision,
checks run, results and remaining uncertainty, even if no defects were found.
Keep architectural proposals separate. A preferred redesign alone never
blocks a release. If the current design causes a defect, report the defect
independently of the proposed solution.
