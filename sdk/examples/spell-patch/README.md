# Patch the radius of one spell

Run `gatekit validate gatekit.toml` and `gatekit package` here.
The native definition under Data/BG3 inherits from the stock
Target_SacredFlame spell. The record under Data/Spells sets TargetRadius
to 15. The omitted Level comes from the parent. No spell is granted to
a character by this example.

GateKit owns the SpellData schema. The project pins that schema's digest
and declares the mapping for Data/Spells. The package contains the
unaltered definition and a separate operation. Inspect the prepared
result at the original virtual path before starting BG3. The materialized
file alone cannot confirm that the game accepted the change.
