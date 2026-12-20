# Screenshots, image sequences and GIFs

In Manager, select **Overview → Capture frame** for a running profile. Its **…** menu also offers **Record GIF** and **Save PNGs and GIF**. Both request five seconds at ten samples per second within 1280 × 720. The second option saves a directory of stills and the replay together. Check the number of saved frames, missed intervals and any warnings in the result.

For custom settings open [**… → Capture options…**](../desktop/README.md#capture-a-running-game) in the profile. Choose a screenshot, sequence or GIF. Enter one or both size limits. For a recording, specify the duration in seconds and either the interval in milliseconds for a series or the sample rate for a GIF. **Capture results** lists recent files and warnings for the selected profile. You can take a screenshot while recording.

For automation use the same profile with the [CLI](../../README.md#launch-capture-and-automation). Replace `Research` below with its name. GateKit selects the source and handles color and encoding automatically.

```text
gatekit shot -p Research --json
gatekit shot -p Research --size 1920x1080 --format jpeg --quality 85
gatekit gif -p Research --json
gatekit series -p Research --interval 100ms --duration 5s --size 1280x720 --gif --json
```

These short commands use the profile's current verified launch. To keep subsequent requests on the same launch, replace `SESSION` below with the `session` value from `status`. The process ID is resolved automatically. Adding `--pid` with `--session` checks it as well. Manager uses both checks when you click a capture action.

```text
gatekit status -p Research --json
gatekit shot -p Research --session SESSION --json
gatekit gif -p Research --session SESSION --json
```

If the game restarts or the original process ends, a pinned request cannot switch to the new process. Check `status` again before requesting another capture.

| Command | What you get |
| --- | --- |
| `shot` | A full-size sRGB PNG by default. Choose JPEG for a smaller, lossy image. |
| `gif` | A looping clip. Defaults are five seconds, ten samples per second and a 1280 × 720 bounding box. Set `--fps` and `--duration` to change the schedule. |
| `series` | Numbered images and a `manifest.json` with per-frame timing and color. Set `--interval` and either `--duration` or `--count`. Adding `--gif` creates `replay.gif` from the same samples, even if you save the stills as JPEG. Use PNG to compare pixels. |

The profile keeps captures under `Captures/<session>` until diagnostic cleanup. Check `path` in the result. To export, give `--output` a new file name for a shot or GIF, or a new directory name for a series. Keep the parent directory available. Existing files are protected. Use `--size` or `--width` and `--height` to shrink images without stretching or upscaling. A series with `--gif` uses the series dimensions.

## In-game controls

In a visible GateKit session open the equipment inspector with **Ctrl+Shift+F10**. With that panel active, press **S** for a screenshot, **G** for a five-second GIF or **P** for PNGs and a GIF together. Press **R** to check the current request. The result shows the saved path, frame count and missed intervals where applicable. **F5** returns to equipment decisions and **Esc** closes the panel. These commands run only inside the active panel. For a hidden session use Manager, the CLI or the [developer console](../host/DEVELOPER.md#capture-from-the-game).

The observer handles requests while the game runs. Wait for publication before exiting. The session can process two stills and one recording at a time across all clients. A new recording replaces the previous recording's status, leaving saved files in place.

## Can I compare these images?

Use `--json` and inspect `color` on a shot, `frames[].color` in a series manifest or `samples[].color` on a GIF. Check the session, dimensions and `color.source` before comparing images. Look for `warning`, `fallback`, `renderer_unavailable` and `clipping_possible`.

| Source | Interpretation |
| --- | --- |
| `DXGI swapchain` or `Vulkan swapchain` | A game frame at presentation, including its UI. Use `frame`, `surface_generation` and `source_qpc_100ns` to identify the sample. This does not establish what appeared after Windows, a driver or a display applied further processing. |
| `Windows.Graphics.Capture RGBA16F` | A window preview. GateKit uses the window's display mode and, on HDR outputs, its SDR white setting. A compositor image can differ from the game surface. |
| `PrintWindow BGRX8` | A limited eight-bit preview. Colors can clip, controls can be absent and a successful paint cannot establish a new game frame. Avoid using it to judge HDR or count rendered frames. |

GateKit prefers a verified renderer in a GateKit session. Vanilla uses the window path. On a private desktop the compositor may be unavailable. A missing source, change of surface or failed transfer can interrupt capture. Check the error and the profile's status. The [developer console](../host/DEVELOPER.md#capture-a-world-transition) can arm a screenshot when a Host world ends. Other event triggers and isolated layers are unavailable.

All files are SDR previews. An HDR source is mapped to a fixed brightness range so a flash need not change the exposure of the whole clip. A display's HDR setting alone cannot identify the game's output. GateKit does not change it or claim to reproduce Auto HDR. Lost highlights cannot be recovered. See the [color reference and validation steps](CAPTURE.md).

For a window capture, keep the full game client on one display. A window
spanning displays or a mirrored output with different white levels can
leave only a limited preview. GateKit checks the current display again
on each request. A detected change in framing, visibility, display mode
or white level can end a recording. Start another capture after the window
settles. For SDR and wide-gamut SDR the white reference is relative to
the display.

## Missing frames and timing

- `missed_intervals` counts gaps. A completed request can still have missed slots. Check `complete` and `error` for early termination. A failed series can leave usable images and a partial manifest.
- GateKit publishes each completed file under its requested name without replacing existing files. After an interruption, earlier numbered images can remain even if the manifest is missing. Treat any leftover temporary file as unverified.
- On a GIF, `frames` counts collected samples before palette reduction. `encoded_frames` counts stored frames. Identical images can share a longer delay. `playback_ms` describes the timeline. Encoding and saving can take longer.
- On a series, `count` is the number of saved frames. A count-based request can take longer when a slot is missed. Use a duration to measure throughput.
- Keep recordings to at most 1,000 scheduled samples. Manager checks this before creating an output directory. The first sample is scheduled at the start and the end of the window is excluded. For example, 10 seconds at 100 samples per second fits exactly. The service limits numbered image data and retained GIF samples to 512 MiB each. A smaller output size or shorter recording helps with large captures.
- Compare moving objects against the sampled PNGs and their timestamps. A static scene can produce identical frames. A fade to black can be valid. A recent incident preview may precede the failure by several frames.

To check a recording against the original pixels, request a PNG series
with its companion GIF. Replace `MANIFEST` with the returned manifest
path and use the [capture checker](CAPTURE.md#verify-the-sampling-schedule)
from the GateKit source tree.

~~~text
gatekit series -p Research --duration 5s --interval 100ms --size 1280x720 --gif --json
gatekit-lab replay "MANIFEST"
~~~

Use a direct renderer capture. The checker decodes the numbered PNGs,
composites the GIF rectangles, and checks frame identity, loop and
playback time. `stationary_pixel_pairs` counts unchanged source pixels
at the same position in adjacent samples. `flickering_pixel_pairs` counts
how many of those changed in the GIF. Palette reduction can still change
color. Review the reported channel errors and inspect the scene.
