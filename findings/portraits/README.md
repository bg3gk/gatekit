# Party portraits

BG3 can store several pictures for one character. A generated portrait can
survive a disguise, and a named portrait can be the only usable picture.
Manager follows the selected save. It does not render the current 3D model.
See [party selection and live comparisons](../../crates/game/PACKAGES.md#party-portraits).

## From appearance to the HUD

```mermaid
flowchart LR
    A[Level up or Magic Mirror] --> B[Icon definition changes]
    B --> C[Build request]
    C -. Rendering and encoding .-> D[WebP]
    D --> E[Client decoder]
    D --> F[Saved image by owner]
    G[Saved party icon] --> H{CustomIconSet?}
    H -->|Yes| F
    H -->|Named| I[Exact DDS in local resources]
    F --> J[Manager preview]
    I --> J
    J -. Compare held-out pixels .-> K[Captured HUD]
```

On Steam build 27290467, the DX11 and Vulkan update functions compare two
values at offsets 0xc and 0x10. The copy happens **before** the builder call.
Neither equality nor the builder return proves that a texture is ready.
The builder can use a supplied string and skip formatting `Icon_%s_%s`.
The client decoder consumes existing bytes. A decoder hit alone cannot
identify the picture displayed. The dotted rendering step remains unresolved.

## Cameras and lights

Run the [read-only survey](../../crates/game/examples/portrait-scenes.rs)
from the checkout with the installed Data directory in `$data`.

```powershell
cargo run --locked -p gatekit-game --example portrait-scenes -- "$data/Shared.pak" "$data/Gustav.pak" "$data/GustavX.pak"
```

Filter the JSON lines by `SYS_PortraitPlayerRace_A`. Keep the source module
and MapKey. The survey joins each object to its own Transform by parent.
It reports explicit fields, without resolving template defaults or rotations.

| Set | Camera XYZ | Actor marker XYZ | Background XYZ |
|---|---|---|---|
| Origin_Wyll | 28, 1.75, 26.75 | 28, 0, 28 | 28, 1.75, 29.5 |
| Halsin | 32, 1.75, 26.75 | 32, 0, 28 | 32, 1.75, 29.5 |
| Minthara | 36, 1.75, 26.75 | 36, 0, 28 | 36, 1.75, 29.5 |
| Minthara_001 | 36, 1.75, 16.75 | 36, 0, 18 | 36, 1.75, 19.5 |

Coordinates are rounded to two decimals. All four cameras have FOV 20
and UseDOF 0. Of 38 named cameras, the two exceptions to FOV 20 are
Elf_Female (18) and Elf_Male (19).

~~~text
Side view of the Halsin markers at X = 32

 Y
1.75     camera                              backdrop
0.00                      actor marker
          26.75              28                29.5     Z
~~~

Minthara's first camera and backdrop are in SharedDev. Both sets of named
lights are in GustavDev. The key lights have intensity 60000 and differ by
10 along Z. Both backgrounds use template `14f5b878-d700-4b5f-b76e-7e271a766b17`.
The suffixes `_001` and `Sony` do not establish runtime selection.

## Diagnosing a bad portrait

Compare a completed save with the same character in the HUD. Check the
selected key, owner and source pixels before changing lighting. A dark
source and a normal source displayed dark need different investigations.
For a framing error record the actual camera, subject pose and head position
in the same generation. Static marker height alone cannot establish framing.
No fix for either symptom has been verified.
