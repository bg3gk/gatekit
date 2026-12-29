---
name: bg3-research
description: Use for GateKit tasks that require new knowledge of Baldur's Gate 3, including explaining unexpected game behavior, tracing engine mechanisms, covering or annotating BG3 machine code, and resolving unknowns during mod development, debugging or tests.
---

# Research BG3 for GateKit

## Decide what to establish

Follow [GateKit's research rules](../../../AGENTS.md#bg3-research) on direct
invocation and for each research subtask, including delegated work. Using an
already verified command within its known conditions needs no fresh analysis.
If the event confirming its effect is unknown, investigate that event before
relying on the command.

State the question, the affected scenario and what evidence would answer it.
For coverage requests, identify the requested functions, branches or data and
what the reader needs to understand about them.

## Use a supported operation

Start at [InAPI](../../../sdk/INAPI.md). Check the interaction and its
prerequisites against bg3.wiki, the installed build's resources and active
overrides. Reuse verified findings under matching conditions. Use Vulkan
by default and group live DX11 checks at the end.

For reversible background work, launch with `--hidden`, then use
`gatekit show -p NAME` and `gatekit hide -p NAME`. Check session, HWND,
recipient and logical size after a visibility change. Check `status`
for native dialogs when startup stalls. For isolation from native
errors outside SDL control, use a separate `--inactive` desktop.

1. Look up the operation in the [SDK catalog](../../../crates/host/DEVELOPER.md#inapi-catalog)
   and rustdoc. Ask `inapi.help` in the running world for current commands,
   extensions, examples and tokens. Check client support and execution phase.
   Some native methods have no console command.
2. Read the baseline programmatically. Match the session, world, player,
   control and target instance. Arm an Event or Watch and confirm its
   initial state or registration before dispatching one checked action.
3. Match the source notification and read back the effect independently.
   A receipt, repeated query or elapsed time cannot replace a signal.
   Treat gaps and uncertain delivery as unknown. Never replay a possible
   write. Release subscriptions, remove temporary rules and check restoration.

Follow the [input selection rule](../../../AGENTS.md#working-with-a-running-game).
When studying bindings, focus or device behavior, use InAPI Input even
if a semantic command exists. When input or coordinates substitute for a
missing semantic operation, identify the gap and consider it for InAPI.
Investigate missing reads or signals behind nonvisual screenshots or
guessed delays. Keep screenshots for visual checks and gap evidence.

## Before changing InAPI

Apply three questions to additions and changes during normal design work.

- **Useful?** Which recurring task becomes easier, faster or more reliable? Check
  whether existing operations, a better example or a local script suffice.
- **Reusable?** What stays the same for a different target? Prefer composing
  or extending a verified operation. Keep routes, quest choices and mod
  policy in scripts. For example, expose available dialogue answers and
  selection by live identity. Let the caller choose which answer advances a quest.
- **Robust under mods?** Identify what overrides can change. Resolve live
  identities and available actions instead of assuming labels, order or
  vanilla layouts. Check a relevant variation and verify the effect. Report
  unavailable or ambiguous targets rather than guessing. State untested limits.

For UI, world, Osiris and Anubis, aim to discover state, observe changes
and act through the same primitives across contexts. Use wiki and resource
evidence to compose a route to a location and story state. Stop once the
requested case is established. Pursue variants only if they affect the decision.

## Prepare the investigation

1. Check [Candlekeep](../../../crates/candlekeep/README.md) first. Read the
   relevant observations, bindings, revisions, limits and competing explanations.
   Identify what is still missing for this build and renderer.
2. Read the current [Tadpole guide](../../../crates/tadpole/README.md) and the
   relevant Candlekeep operations. Check available capabilities against the
   tools in use before selecting commands. Use Tadpole by default for memory
   and machine code. Keep research artifacts in the separate research directory.
3. Locate the relevant game objects, events, functions or resources. Limit
   observations to the target image or session. If work is split, give each
   researcher the question, scope and skill path. Coordinate one Candlekeep
   writer and one writer per Ghidra project.

## Choose evidence

Use the [evidence requirements for location, read and action](../../../design/evidence.md#three-different-claims).
An address alone establishes neither safe access nor gameplay meaning.
Static analysis can settle a question about a branch condition. To claim
that the branch ran in a particular scenario, find matching execution evidence.

Reuse observations that cover the question. When a trace is needed, choose
the smallest scope that can distinguish the explanations. Start locally when
the target is known. Broaden to process-wide tracing when the path is unclear.
For a diff, compare the same process instance under matched conditions,
varying the behavior under study. Check filters, gaps and dropped samples
before drawing conclusions from missing events. Verify the effect of an
experimental trigger independently.

For questions settled by resources or other direct evidence, record and
review the findings without forcing a machine code investigation.

## Test a causal hypothesis with Tadpole

When observation leaves competing explanations, predict how the game should
respond to changing one field or instruction sequence. Record a matched
control, confirm the target's identity and lifetime, save the original bytes
and plan how to restore the state. Choose the smallest
[Tadpole intervention](../../../crates/tadpole/README.md#writes-freezes-and-machine-code)
that distinguishes the predictions.

- Use `write` to test whether a single change affects the next interaction.
  Supply the original bytes as `expected`. The comparison and write are
  non-atomic. Read-back verifies the bytes only.
- Use a short `freeze` when the engine rewrites the field before the
  interaction and the hypothesis depends on holding its value. For an
  event-driven test, use `freeze_start`, check `freeze_status` for writes
  and errors, then call `freeze_stop` before the target can expire. The
  game can change the value between writes. Stopping leaves the bytes in place.
- Use `patch_prepare` and `patch_apply` when the question concerns a specific
  instruction sequence and changing data cannot isolate its effect. Check
  control flow and ABI constraints first. Use `patch_revert` in the same
  persistent session. Closing the session leaves the patch applied.

For managed freezes and patches, attach with `write:true` in a persistent
session. Measure the predicted gameplay effect independently. After stopping
any freeze, recheck object identity and current bytes before restoring data.
Investigate unexpected changes instead of overwriting them. Verify restoration
of both bytes and behavior and record any persistent effects or uncertainty.

## Iterate over engine code

1. Follow the trace or static references to the relevant instructions.
   Disassemble them and match the executable SHA-256 and entry RVA to the
   catalog. Check live bytes when in-memory changes could affect the result.
2. For each function under investigation, read its
   [annotated C pseudocode](../../../crates/tadpole/README.md#inspect-a-function)
   with Tadpole's `inspect-file`. Check the catalog revision. Treat reconstructed
   types and control flow as hypotheses. Compare decisive branches, calls
   and field accesses with disassembly and relevant runtime observations.
3. Record each coherent group of supported names and comments in Candlekeep.
   If another researcher owns the write, have them commit the group before
   refreshing. Follow the naming rules below.
4. **After every such group, refresh and reread the affected pseudocode.**
   For catalog-only edits, reuse your unchanged saved listing for the same
   image and entry when supported. Decompile again after changes to analysis,
   signatures or types, or if the listing cannot be validated.
5. Check the revision and which annotations actually appeared. Inspect missing
   or ambiguous entries directly in Candlekeep. Preserve ambiguity when
   multiple bindings fit. A failed overlay can leave plain C in the result.
6. Reconsider the caller and its branches in light of the new names. Check
   new interpretations against independent evidence. Follow the next relevant
   dependency or collect another trace if execution can resolve the question.
   Repeat until the goal is met or the remaining uncertainty is blocked.

## Name and document what the evidence supports

Give functions, arguments, local variables, fields, types, globals and constants
meaningful names as their roles become clear, using the available annotation
support. Refine names as evidence improves. For example, use `CheckStateFlags`
when only the flag check is known. Reserve `CanEquipItem` for a demonstrated
equipment decision. Record an unnamed finding if no useful name is justified.

Explain non-obvious conditions, side effects and dependencies in comments.
Distinguish observations from hypotheses. Preserve corrections, conflicting
evidence and negative results. Record all substantiated incidental findings,
but pursue additional dependencies only when they advance the requested goal.
Link related conclusions to shared evidence once.

## Close the investigation

Stop when the evidence answers the question or an agreed stop applies.
Try alternatives that could resolve a remaining uncertainty. If blocked,
report attempts and the next decision to the coordinator or user.

On both success and blockage, reread the final annotated code where applicable.
Reconcile conclusions with the original evidence and review the saved records
under [GateKit's recording rules](../../../AGENTS.md#bg3-research). Correct
discrepancies and repeat the refresh cycle for any further annotations.

Before handing off local Candlekeep work, run
`candlekeep --db LOCAL check-shared SHARED.jsonl` against the latest shared
export. Even a shorter history can contain unique findings. If the check
fails, keep the database, journals and evidence, report the gap and follow
the [handoff procedure](../../../crates/candlekeep/README.md#hand-off-local-work).

Report the answer, supporting evidence, build and renderer, limits, outstanding
questions and verified Candlekeep IDs. Identify any failed or unverified writes.

Apply the [standing approval for shared improvements](../../../AGENTS.md#shared-improvements)
as gaps arise in InAPI, Tadpole or Candlekeep. For a separate task, include
the concrete use case and the smallest check that would demonstrate success.
