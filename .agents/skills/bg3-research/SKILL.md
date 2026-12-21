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

Use the [evidence requirements for location, read and action](../../../design/architecture.md#three-different-claims).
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

Stop when the evidence answers the original question or covers the requested
scope. If a method fails, try the remaining approaches that could resolve the
uncertainty. If exhausted, complete the review below, explain the blocker,
list what was tried and ask the user to decide the next concrete step.

On both success and blockage, reread the final annotated code where applicable.
Reconcile conclusions with the original evidence and review the saved records
under [GateKit's recording rules](../../../AGENTS.md#bg3-research). Correct
discrepancies and repeat the refresh cycle for any further annotations.
Report the answer, supporting evidence, build and renderer, limits, outstanding
questions and verified Candlekeep IDs. Identify any failed or unverified writes.

Collect tooling friction as it arises. At the end, check whether existing
features already solve it and weigh recurring benefit against complexity and
maintenance. For improvements useful across investigations, describe the
problem, expected benefit and trade-offs. Explicitly ask the user before
implementing changes to Tadpole or Candlekeep.
