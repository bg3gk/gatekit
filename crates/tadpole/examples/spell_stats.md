# Inspect BG3 spell data

This read-only probe targets Steam build 27290467. Offline mode verifies the executable and adjacent SDL2.dll, then decodes the RIP-relative registry references recorded in [Candlekeep](../../candlekeep/data/catalog.jsonl).

```powershell
cargo build --release --locked --offline -p gatekit-tadpole --example spell_stats
$probe = "target/release/examples/spell_stats.exe"
& $probe --image "$bin/bg3_dx11.exe"
& $probe --image "$bin/bg3.exe"
```

Load a test save in an isolated profile. Wait for the renderer to reach Running and leave the scene idle. Use the PID returned by that launch. The example opens the process for queries and reads only. It requires two matching samples. Discard results if the session changes or the scene reloads.

```powershell
& $probe $game.pid --children --lookup b722614a-303f-411a-bb19-a1882ad1f4cc
```

- The probe resolves `Projectile_MagicMissile` by name and checks its prototype. `TargetRadius` uses a pooled FixedString. Compare the resolved value across runs. Object indices and string IDs can change.
- `--children` reports direct `using` references from other spell prototypes. A child can override an inherited field.
- `--list UUID` and `--progression UUID` select the typed records. The defaults cover the Eldritch Knight scroll list and Wizard level 1 multiclass progression. Selector counts refer to the list GUID in each selector.
- `--lookup UUID` checks keys across registered GUID banks. A matching key identifies a bank and row. Only SpellList and Progression payloads are decoded.

Repeat with identical game data and just the intended edits. Compare list membership, ordering, selector references and counts separately. Registry inspection establishes what BG3 loaded. Verify casting range and level-up choices in gameplay before describing those interactions.
