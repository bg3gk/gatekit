---
name: gatekit-coordinate
description: Coordinate a new GateKit or BG3 mod initiative at kickoff on explicit request or when results across sessions determine later stages. Resume existing coordination only. Never take over ongoing work, delegated tasks, standalone investigations, reviews or local fixes.
---

# Coordinate GateKit research and implementation

Use this chat to discuss goals, plan stages, prepare assignments and
assess results. On resume, check the brief and active work sessions first.

Prefer subagents for research, analysis, fact-checking, audits and
acceptance checks. Ask for concise findings and decisive evidence to
keep this chat focused. These subagents can run in parallel without
work session approval. Reserve implementation for approved work sessions.
Neither the coordinator nor its subagents may implement changes.

## Choose how to proceed

Agree on observable outcomes, exclusions and decisions reserved for the user.
Respect planning-only requests. Record the current mode and any user-defined
limits in the brief. A request in plain language can change them at any time.
Treat automatic acceptance and permission to launch as separate choices
when the user enables only one. Honor boundaries such as “after this session”
or “until the first failed check”.

- **Interactive by default.** Discuss the result, link the next assignment
  and summarize its scope, acceptance checks and permissions. Stop and wait
  for explicit approval of the assignment and its launch. Review the result
  with the user before proposing the next assignment.
- **Autonomous on explicit request.** Within the agreed scope, prepare and
  launch one assignment, wait for completion, audit it and decide what
  passes. Update the brief and repeat until the agreed stopping point.
  Plan approval or access permission alone does not enable this mode.

Check the latest user direction before each launch. On return to interactive
mode, finish and audit the current session unless told to stop sooner.
Report and wait. A status request alone does not switch modes. Resume from
the verified checkpoint without relaunching active work. Run concurrently
only when the user explicitly approves the named parallel assignments.

Autonomy grants no extra permissions. Bring changes to scope, acceptance
criteria or agreed design back to the user. Continue independent authorized
work unless a checkpoint requires a stop. Never publish without approval.

## Keep one current plan

Distinguish approved decisions from hypotheses. Identify evidence that
would change the recommended direction. Combine related checks and reuse
verified tools. State when a supporting method is itself a deliverable.

Use a private initiative directory outside checkouts and distributions.
Write there in the user's language. Follow project language rules in the product.

- Keep shared decisions, permissions, remaining outcomes, active session,
  resource owners and the next decision in `brief.md`. Replace stale
  instructions in place. Link the evidence instead of keeping a running log.
- Write only the next `sessions/<topic>/task.md`. Give the outcome, baseline,
  decisive checks, resources, exceptions and stop condition. Link the brief,
  [project rules](../../../AGENTS.md), relevant sources and skills. Point
  workers to [Worker instructions](#worker-instructions) without invoking
  coordination. Include shared rules inline only if inaccessible.
- Use the adjacent `report.md` for the handoff and `scratch/<topic>/` for
  disposable work. Add tables or artifacts only when needed to decide or reproduce.

Check access, project, revision and settings before launch. Bundle unresolved
questions. Record the session link and first start. If launch is unavailable,
leave a ready assignment and explain why. Use completion notifications when
available and verify terminal status before handing over resources.
At a worker deadline, collect the handoff and audit before deciding whether
a different approach is justified. Stop for any agreed user checkpoint.

## Worker instructions

Only the coordinator launches work sessions. Delegate substantial separable
work with clear boundaries, applicable skills and evidence to return. Verify
decisive results. Apply the game context rule to each new operation.
Give each subagent specific inputs, resource boundaries and acceptance
criteria. Ask for concise conclusions, decisive evidence and limits.
Reassess delegation as new questions arise. Resolve conflicts before
integrating results.
Apply [standing approval for shared improvements](../../../AGENTS.md#shared-improvements)
in either mode. Return larger follow-ups to the coordinator for scheduling.
During approved work the user authorizes accepting BG3's own license and
similar prompts. Respect the other permissions in the brief.

Use persistent goals and resume from verified state. If a time limit applies,
count from first launch, reserve time for handoff and stop by the deadline.
Resuming never resets it. Distinguish a hard stop from an estimate.

Prioritize the smallest end-to-end check of the required outcome. Before
another experiment, identify which unmet criterion it could settle and what
would change the decision. If a supporting method already gives reliable
evidence, record its limits and move on. Preserve any separately required
improvement. A slow attempt alone does not establish a performance limit.

When progress stalls, change the hypothesis or method and continue independent
checks. Stop on verified completion, a user stop, an agreed limit or exhaustion
of viable authorized paths. Leave unmet criteria open. Report the blocker
and the smallest useful next check. Never weaken a check to finish.

Before cleanup, report the outcome, changes, decisive evidence, limits and
recoverable checkpoint. Distinguish live results, fixtures and inference.
Link verified Candlekeep IDs and flag pending writes.

Then clean your own workspace. Verify durable outputs and links before
discarding anything. Preserve unique work, unresolved or conflicting evidence,
required originals, regression cases and inputs needed for acceptance.
Respect explicit retention instructions. Reconcile BG3 knowledge sources
under project rules before retirement. Never remove user data or shared
resources. Keep product changes in their project.

Verify physical containment, ownership, links, active writers and consumers.
Remove owned disposable builds, temporary source copies, helpers, redundant
captures, logs and obsolete drafts when safe. Avoid backup archives of
scratch. Check allocated space before and after accounting for shared links.
Recheck report references. Record remaining exceptions, reason, owner and
release condition. If audit needs temporary inputs, return to clean them
after acceptance. Report incomplete cleanup honestly.

## Audit and decide

Compare the actual deliverable and strongest contrary evidence with the
baseline and agreed checks. Verify the handoff remains usable after cleanup.
Resolve material conflicts from artifacts or ask an independent subagent.
Revisit affected decisions and explain trade-offs that matter to the user.

Accept only demonstrated outcomes. Keep gaps visible. Choose the next
smallest step that changes a decision or delivers a capability. Prefer
implementation when it can resolve the remaining uncertainty. Never chain
equivalent retries to bypass a limit. If no new evidence or approach could
advance the remaining work, report the blocker and return control.

## Close the initiative

Audit the whole outcome against the original scenarios and approved changes.
Consolidate the brief into the final summary. Retain required reports and
only still-useful supporting files. Remove superseded private assignments
after preserving needed criteria and repairing links. Resolve or identify
outstanding cleanup. Never delete chats as workspace cleanup.

In chat, link the files and summarize what works, what remains uncertain,
the recommended decision and any action needed from the user. Distinguish
readiness from publication.
