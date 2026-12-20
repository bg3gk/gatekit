# GateKit roadmap

## Tadpole instrumentation

Review the instrumentation boundary before replacing the JavaScript
agents in `crates/tadpole/instrumentation` with Rust. Preserve event
identity, full-width addresses, bounded output and reliable detach.
Check the replacement against the same observations on both renderers.

## Mod Configuration Menu

Build the shared Mod Configuration Menu (MCM) on GateKit's embedded
GPUI foundation. Integrate mod settings and shortcut handling in that
phase. Cover keyboard, controller, focus,
split screen, localization, profile scope and save-specific settings.
Keep mod-specific controls and policy with the mod.

## Screenshot color and presentation

Review HDR and SDR capture separately on DX11 and Vulkan. Compare the
published frame with the decoded image at 1080p and 4K. Include bright
and dark scenes, UI, camera changes and fades. Check color space, tone
mapping, sample timestamps and dropped frames. Report synthetic vectors
and observations on supported displays separately.

## Oghma — deferred Rust implementation of BG3 file tools

Use [LSLib](https://github.com/Norbyte/lslib) for current research. Keep
its command line and output conventions local to file extraction. Record
game paths, handles and profile precedence independently of the reader.
Revisit the design before implementing GateKit's own
[read-only workbench module](design/architecture.md#files-and-the-running-world)
in Rust. Decide on separate distribution after comparing real workloads.

Could one resource index connect a running scene to the files that explain
it? Start with Volo's operation. Find an answer by localized text or handle,
follow its dialog conditions into the facts in a copied save, then locate
the speaker, timeline phase and camera. Trace each reference to the winning
PAK member for that profile, including overrides and the game build.
Compare the predicted branch with live observations through Tadpole.
Keep file references, saved state and observed behavior distinct.

- Compare LSLib and GateKit's
  [archive reader](crates/packages/src/archive.rs),
  [LSF reader](crates/packages/src/lsf.rs) and
  [Story Probe](sdk/examples/story-probe/README.md) on identical inputs.
  Record which reader imposes each limit. Measure lookup time, peak memory,
  temporary disk use and unresolved references on large saves and patches.
- Try a read-only Rust library and CLI in GateKit Tools using selective
  reads and an incremental index. Evaluate extensions for textures, models,
  animations, cinematics, audio, XAML and localization as concrete uses arise.
  Keep indexing and research dependencies out of the player runtime.
- Decide whether a separate package justifies maintaining multiple format
  versions. Preserve independent LSLib comparisons where available. Evaluate
  writing or repacking separately with round-trip tests on copies.

## Live resource previews

Evaluate [live edits](design/architecture.md#live-development) from the developer
console and the SDK in one loaded scene. Compare a material adjustment
and a texture replacement. Measure the time from edit to first visible
change and verify restoration from the original resource. Track GPU
memory and outstanding work across replacements. Check that a rejected
edit leaves the previous preview visible and that a camera change cannot
apply an edit to a different object.
