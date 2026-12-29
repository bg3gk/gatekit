# Capture protocol and validation

See the [capture guide](capture-color.md) for Manager and CLI controls.
Use the [capture requirements](../../design/runtime.md#capture-acceptance)
to select scenes, renderers and output sizes. Check acquisition time,
source identity and file publication separately. A successful request
does not establish what appeared on a display.

Build the optional checker from the workspace root on Windows x64.
Use the executable under `target/release` for the commands below, adjusting
the path if you set `CARGO_TARGET_DIR`.

~~~text
cargo build --release --locked --offline -p gatekit-game --bin gatekit-lab --features frame-research
~~~

## Windows color has three separate inputs

The [capture crate](../../sdk/capture/lib.rs) owns the packed surface
rules and color transform. Host verifies DXGI declarations and the Vulkan
layer qualifies each swapchain. Manager decodes the resulting declaration
without depending on a scene or a native screenshot request. A separate
[scene check](../../sdk/capture/scene.rs) applies only to temporary engine
targets. The linear window path uses its own display and white level.

1. **The game surface.** [DXGI](https://learn.microsoft.com/en-us/windows/win32/direct3darticles/high-dynamic-range) treats an ordinary ten-bit UNORM swapchain as sRGB by default. Observe successful [color-space changes](https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_4/nf-dxgi1_4-idxgiswapchain3-setcolorspace1) over the lifetime of that chain. A late attachment may miss a change. [Vulkan](https://docs.vulkan.org/refpages/latest/refpages/source/VkSwapchainCreateInfoKHR.html) supplies both image format and [color space](https://docs.vulkan.org/refpages/latest/refpages/source/VkColorSpaceKHR.html). A PQ transfer with BT.2020 primaries differs from linear extended sRGB.
2. **The capture point.** [Windows Graphics Capture](https://learn.microsoft.com/en-us/windows/apps/develop/media-authoring-processing/screen-capture) can lose highlights in an eight-bit intermediate. Keep FP16 precision through acquisition and processing when extended range is possible. WGC delivers its own surface. Applying the game's PQ decoder to a linear window sample would decode it twice. [Auto HDR](https://support.microsoft.com/en-us/windows/hardware/display-graphics/use-auto-hdr-for-better-gaming-in-windows) can enhance an SDR game later in the path. The pre-enhancement game frame and a window sample may legitimately differ. Test where the effect is visible. Neither guarantees a match to panel processing.
3. **The output containing the window.** The [Windows SDK](https://github.com/microsoft/win32metadata/blob/91b85c95305645db8495f88c016dde0a1f324aab/generation/WinSDK/RecompiledIdlHeaders/um/wingdi.h#L3205-L3241) distinguishes active SDR, wide-gamut SDR and HDR. Prefer `DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO_2` where available. On older systems use available output information and keep unresolved distinctions explicit. Match the greatest window intersection and actual display path. Refresh on monitor, mode, scale or profile changes. [Advanced Color](https://learn.microsoft.com/en-us/windows/win32/direct3darticles/high-dynamic-range) can invalidate a cached DXGI factory. [ICC behavior](https://learn.microsoft.com/en-us/windows/win32/wcs/advanced-color-icc-profiles) changes with system color management. Applying a monitor profile again or embedding it into a portable preview can distort colors.

### Ten-bit DX11 control

Run `gatekit-lab dxgi` outside BG3. This creates a separate ten-bit composition
swapchain and leaves it unattached. Record the DXGI image digest, table,
method and declaration steps. The control reads the first 512 words after
each request. Keep only offsets that agree with every successful declaration
and retain the last successful value across rejected requests.

Compare the DXGI image digest, interface table and `SetColorSpace1`
method with the [Host declaration check](../host/src/player/dx11/declaration.rs).
The offsets are private to that implementation. Read both words at the
qualified pair and require agreement. Cross-check the [application HDR
state](../candlekeep/data/runtime.md#dx11-application-hdr-state) on the
matching game image. Retained metadata alone cannot prove HDR. A missing
declaration cannot prove SDR.

### White levels and reproducible checks

Windows HDR scRGB assigns 80 cd/m² to linear neutral 1.0. On an SDR display, 1.0 is display-relative white. The [per-output SDR setting](https://learn.microsoft.com/en-us/windows/win32/api/wingdi/ns-wingdi-displayconfig_sdr_white_level) expresses a multiplier in thousandths. A value of 2000 means 160 cd/m², so an SDR white already scaled by the HDR compositor can arrive as scRGB 2.0. Normalize that scale once for such a sample. An independent PQ render target has its own absolute scale. The 203 cd/m² reference is a [production convention](https://www.itu.int/dms_pub/itu-r/opb/rep/R-REP-BT.2408-8-2024-PDF-E.pdf#page=15), never a measurement of BG3's chosen paper white.

Use the following neutral full-range test vectors before the display transform. Values are rounded calculations from the [ST 2084 decoder](src/capture/bridge.rs). Use independent reference vectors in tests.

| 10-bit PQ code | Approximate cd/m² | Equivalent HDR scRGB |
| --- | ---: | ---: |
| 0 | 0 | 0 |
| 497 | 79.98 | 1.000 |
| 594 | 202.92 | 2.536 |
| 769 | 998.93 | 12.487 |
| 1023 | 10000 | 125 |

The same code 497 in full-range ten-bit sRGB is about 124 on an eight-bit sRGB scale. This pair catches selection by bit depth. Separately test the SDR brightness slider with identical renderer pixels. Only sources that actually incorporate that scaling should change normalization.

For a portable SDR image the target is fixed. Compare the current fixed shoulder against a reference conversion using [ITU-R BT.2446](https://www.itu.int/pub/R-REP-BT.2446-1-2021) or a calibrated [Direct2D reference](https://learn.microsoft.com/en-us/windows/win32/direct2d/hdr-tone-map-effect) with documented input and output levels. Choose by highlight separation, skin and saturated spell colors, static UI stability and cost. A different curve for each frame can make constant subtitles pulse during a bright flash.

## Renderer protocol

The [service](src/capture/service.rs) pins a game lifetime and its client window. The [request API](src/capture/api.rs) separates acceptance from publication. The [session limit](src/capture/admission.rs) admits two shots and one recording across processes. Each publisher takes a nonblocking [exclusive byte range](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-lockfileex) beyond the end of the verified game receipt. Its contents and length remain unchanged. Closing the handle releases the reservation even when the publisher exits without running destructors. A different session or profile has its own receipt. Within a process a worker combines pending requests with the same bounds and puts ordinary work ahead of periodic previews. The independent [incident observer](src/capture/observer.rs) keeps its preview slots separate. It shares the renderer transport with CLI clients.

### Identity and transfer

1. A non-vanilla Player plan selects a [private renderer](src/capture/bridge.rs). The session directory `GateKit/Player/Capture-<player session>` holds either `dx11.json` or a Vulkan loader manifest, and a single `ready.json` when available. Distinguish the 32-hex Player identity from the outer launch session reported in capture JSON. Vanilla does not activate this producer.
2. The [transport](../session/src/capture/transport.rs) checks protocol `gatekit-surface-5`, Player session, renderer, PID and creation FILETIME. A pinned process supplies the unnamed section handle. The `GKFRAME5` header repeats the birth and session and identifies a reader mutex and completion event for each of two slots plus a command event. Build Host, Canary, the observer and consumers together. Files contain setup metadata only.
3. Each slot has a 4,096-byte header and space for up to 4,096 × 2,160 × 4 bytes of top-down packed pixels. Dimensions must each fit 1–8,192. The first 256 bytes of each header stay outside the length-delimited UTF-8 JSON. Both sets of control words fit at the start of the first header. [Reserved page-file backing](https://learn.microsoft.com/en-us/windows/win32/api/memoryapi/nf-memoryapi-createfilemappingw) commits only that header at startup. Each slot grows to its largest sampled extent. Both 4K UHD slots together take at most 66,363,392 committed bytes including headers. Larger supported shapes can reach 70,787,072 bytes. These pages remain committed until the [views and mapping close](https://learn.microsoft.com/en-us/windows/win32/api/memoryapi/nf-memoryapi-mapviewoffile). GPU resources, conversion and encoding buffers are separate.
4. The reader publishes the desired size, serial and earliest eligible performance-counter time. A recording can reserve the next scheduled sample in the other slot without waiting for the first transfer. It never waits for that extra reservation or reserves further ahead than one observer period. The producer claims at most one due request per presentation. A triggered shot has priority over the earliest ordinary request. The surface generation, source frame number, wall time and performance-counter time belong to that presentation.
5. The worker writes pixels and metadata before signalling completion. Check lengths, serial, dimensions, generation, positive frame ID and source counter against the request before decoding. Delivery follows request order even when workers finish out of order. After the sampling window closes, drain a previously claimed final frame without issuing another request. An unclaimed reservation can be cancelled immediately. Cancellation of a claimed transfer leaves ownership with the writer until it retires. Neither a timeout nor an abandoned reader proves the GPU has finished.
6. The [DX11 path](../host/src/player/dx11.rs) checks the oldest pending event without flushing, maps with `DO_NOT_WAIT`, respects row pitch and copies on a worker. The owning context unmaps. In that same Present it can submit the next copy to a separate staging texture. Retain at most two staging textures and queries, each with a single-sample resolve texture only for multisampling. [Vulkan](../vulkan-canary/src/capture.rs) requires a readable, exclusive, opaque, single-layer image. Its [transfer](../vulkan-canary/src/capture/transfer.rs) consumes the original waits and signals a replacement for presentation. A [worker](../vulkan-canary/src/capture/bridge.rs) handles fence completion. Reuse of a presentation semaphore depends on reacquiring its image.

The periodic incident observer can take an already completed sample under the reader mutex. This avoids a second GPU transfer while another client records a clip. The slot must be idle, with matching serial, generation and size. Its source counter must advance beyond the last preview and fall within one observer period. `shared_sample` records reuse. Preserve the original timestamp for incident age. Shots, series and clips always require a sample at or after their request.

A timed [series](src/capture.rs) uses half-open intervals. A reservation
retains its own requested deadline even if the reader collects it late.
For example, at 205 ms the reader may still collect the reserved 100 ms
sample and ask for a successor in the open 200–300 ms interval. Without
that reservation, the new request belongs to 200 ms. The worker checks
the deadline again after gaining a reader mutex. An expired successor
reports `expired_successor`. Completion of work already sent can still
fall in a later interval. A count-limited request keeps its fixed number
of attempts. Measure coverage with a duration-limited series.

#### Incident age

The [launcher](src/launch/monitor.rs) keeps the two most recent validated
CPU previews with their own dimensions, pixels and metadata. The reader
checks the session-bound digest before recording readiness. The
[exception filter](../session/src/fault.rs) samples QPC before file or
dump work. Its fixed `GKFAULT2` notice carries that reading. Build the
filter and launcher together. On a verified notice the [launcher](src/incidents/runtime.rs) freezes
the previews before collecting the dump.

Read `age_reference` in the [incident report](src/incidents.rs).
`exception_filter` means handler entry. `exit_observed` marks the launcher's
observation of process exit, which can be later than the failure.
`timeout_observed` marks a launch timeout and leaves the game running.
The incident, source sample, preview readiness and reporting timestamps
use the same performance counter in 100 ns units. `age_ms` spans sample to
incident. `report_delay_ms` spans incident to report preparation. File
times and wall clock adjustments affect neither. A client paint carries
`sample_clock = readback_estimate` and cannot establish presentation age.

`preview_slot` identifies the newest retained image verified strictly
before the incident. The older slot can qualify when the most recent
verification finished too late. If both candidates fall outside the
boundary or the clock is unavailable, retain the reason and omit the
image. An individual incident cannot establish the p95 preview budget.

The [command channel](../session/src/capture/transport/commands.rs) reserves a separate 16 KiB after the two pixel planes. The observer and in-game controls commit this part of the section on connection. An unnamed event wakes the observer between previews. It also checks the queue before each wait. The observer submits captures to the same session service as Manager. It keeps sampling previews while files are being encoded. A staged command dropped before submission causes no capture. A request expires after the normal surface response deadline if the observer has not claimed it. The observer checks the bounded options again before admission. No in-game request can select a path or invoke a program.

Each ticket identifies the Player session and a serial. The two still slots and one recording slot retain their latest receipts until reuse. Recheck the serial after reading the atomic reply. A stale serial, a missing observer or a busy publisher yields an explicit failure. A successful queue operation alone establishes neither service acceptance nor publication. Check the receipt for a completed file, partial playback, warning and missed slots. See [developer commands](../host/TRACE.md#capture-from-the-game) and [ordinary controls](capture-color.md#in-game-controls).

Use `color.transport_slot`, `prefetched` and `next_reserved` to identify overlaps. For a new request, subtract `eligible_qpc_100ns` from `source_qpc_100ns` and divide by ten for `wait_present_us`. A reserved frame can be ready before its decoder starts. `transport_us` measures time spent by that decoder acquiring the sample, while `readback_us` measures time from presentation to the worker copy. These durations overlap.

### Verify the sampling schedule

Run the [cadence check](src/bin/gatekit-lab/cadence.rs) on a completed,
duration-based series from a renderer. Pass the actual manifest path.
Use `--pixels` to decode the numbered lossless PNGs beside it. Other
paths inside the manifest do not select files. The separate replay
check also requires the corresponding `replay.gif`.

~~~text
gatekit-lab cadence path/to/manifest.json --pixels
gatekit-lab replay path/to/manifest.json
gatekit-lab replay path/to/manifest.json --region 500,250,220,260 --region 1090,32,128,90
~~~

Choose up to 16 [rectangles](src/bin/gatekit-lab/regions.rs) inside the
output image in top-left X,Y,width,height pixels. Place one over a flash
and one over an unchanged HUD element. Check the sample's frame ID,
`source_qpc_100ns`, mean and maximum linear sRGB luminance, black and
white counts, channel errors and changes at stationary pixels. Compare
the first maximum of the mean (`peak_mean`) and its time integral
(`integral_y_ms`) on the PNG timeline and the rounded GIF timeline.
Timing quantization can omit a very short flash. In that case the
one-based sample appears in `zero_delay_samples` and its `gif` is null.
These comparisons measure the SDR image after conversion. They cannot
recover highlights lost before the PNG or identify a scene by themselves.

- The requested window is half-open. Slots start at zero and occur
  every `interval_ns` before `duration_ns`. A series with a fixed frame
  count has different overrun semantics and no such window.
- In `frames[].color.schedule`, add `epoch_ns` to `scheduled_ns` for the
  deadline or to `dispatch_ns` for the instant the scheduler entered
  that iteration. A prefetched presentation can precede dispatch.
  `sampled_ns` is the source instant relative to recording start.
  Rounding down to whole milliseconds must reproduce `elapsed_ms`.
- `missing_slots` refers to request deadlines. `presentations_per_slot`
  counts actual source samples in each time bucket. A late response
  can leave one bucket empty, double another or fall beyond the window.
  Samples use one-based numbering matching the PNG names.
- `fresh` counts distinct presentation IDs before GIF coalescing.
  Identical pixels on two fresh frames are valid. The optional
  `rgb_hashes_sha256` is SHA-256 of the ordered concatenation of the
  binary SHA-256 digests of the decoded RGB8 frames. Check the reported
  dimensions, aggregate PNG lengths and duplicate pairs as well.
- `complete` indicates a valid audit with no repeated IDs. Check
  `missed` independently. The checker rejects changed source identity,
  nonmonotonic clocks, inconsistent durations and malformed payloads.
- A successful reservation is `immediate`, `reader_released` during
  current readback, or `abandoned_reader` after reclaiming an idle
  plane. If both handles signal, the current frame wins. The current
  deadline never moves. `reader_busy` means that the other plane was
  busy when first checked and no handoff occurred. `transfer_retiring`
  indicates a live transfer still owns the pixels. `no_successor`
  and `outside_horizon` are normal limits. Investigate `invalid_gate`
  and `clock_unavailable` as acquisition faults.

Check `origin_qpc_100ns` against the source timestamps. For each source
time Q in 100 ns units and elapsed milliseconds M, a common start must
satisfy `Q - 10000 M - 9999 <= start <= Q - 10000 M`. Prefer recorded
scheduler timestamps. A deadline inferred from eligibility is an estimate
because a late request can become eligible after a later deadline.
Playback duration alone cannot recover the requested window.

### Inspect unscaled pixels

Use [fragment](src/bin/gatekit-lab/fragment.rs) for a small effect
inside a large GateKit RGB8 PNG. Coordinates are zero-based pixels
measured from the top left of the recorded image. Supply one rectangle
fully inside the source and a new directory below an existing parent.

~~~text
gatekit-lab fragment shot.png --region 2300,800,256,192 --output detail
gatekit-lab fragment series/000024.png --manifest series/manifest.json --region 500,250,220,260 --output pair
~~~

The first command saves unchanged RGB samples as `source.png`. The
second checks a complete renderer series, including sample order,
clock, identity, dimensions and total PNG bytes. A six-digit frame
name requires its adjacent manifest. For a lossless series with a GIF,
keep `replay.gif` and every numbered PNG in that directory. The lab
composites the changed GIF rectangles and extracts the corresponding
region to `gif.png`. It locates the sample by its rounded playback
interval. A coalesced image can cover several samples. A split hold
can span multiple encoded frames. A sample rounded to zero duration
has no unambiguous peer and the command fails.

Read `fragment.json` only after successful publication. It includes the
input file hash, rectangle, original dimensions, output PNG hashes and
hashes of top-down RGB bytes. For a series it adds the manifest hash
and selected presentation identity. For GIF comparisons it adds the
animation hash, one-based inclusive encoded frame range, half-open
playback times, luminance and channel errors. These hashes identify the
files used for this check. Keep the original capture and its evidence
for verifying provenance. A portable SDR crop cannot recover the
original HDR signal.

### Capture the first eligible scan

The [developer command](../host/TRACE.md#capture-a-world-transition)
uses the [event reader](../session/src/capture/transport/commands/event.rs). The
observer admits it as one ordinary still. Its output thread reserves
plane 1 without waiting for another reader. A separate thread on an
inactive desktop performs the same operation there. Plane 0 remains
available to previews, recordings and ordinary shots. An armed request
uses no extra image plane. It can prevent a recording from reserving a
successor while its current transfer runs.

1. Verify the capture observer, command serial, client epoch, active
   world and renderer generation. Recheck window identity and dimensions
   around readback. Publishing `armed` requires the reader lease.
2. The [Host](../host/src/player/developer.rs) samples QPC at its world
   event boundary before enqueueing inspector work. It replaces the
   specific armed ticket with the source timestamp in one atomic
   transition. Inspector delivery can lag or drop a record.
3. DX11 scans under the renderer state guard before staging. Vulkan
   scans after confirming a supported presentation, chain and queue.
   The optional CPU timing marker precedes this scan on both paths. The previous
   armed scan must precede the source stamp and the scan claiming the
   signal must follow it strictly. A late producer whose timestamp
   crosses another armed scan cannot establish first-frame order.
4. The first scan owning the signal must produce the transfer. An early
   return, failed copy, invalidation or missing response ends the request.
   Reader cancellation during a transfer keeps the plane unavailable
   until the writer retires. The reader never substitutes a later frame.

Preserve the receipt with the PNG. The trigger records submission,
arming, deadline, the last observed armed boundary, the event and the
claiming scan in QPC units of 100 ns. Match its profile ID, Player
session, image digest and decimal process creation FILETIME against the
independent launch receipt. The armed boundary starts at the
arming time if no intervening scan observed the reservation. The proof
is limited to scanned callbacks on one captured surface. It excludes
calls outside that phase, visible scene changes and physical display
timing. Use [separate observation tests](../session/src/capture/transport/commands/event/tests.rs)
for the counter race, a missed first copy, two waiting readers, stale
worlds, command exhaustion, explicit cancellation and the notification
rights of a separately connected Host.

~~~text
cargo test --locked --offline -p gatekit-session --lib capture::transport::commands
~~~

For a live check, start the test profile with `--develop`. Supply the
private game view's `Workspace` directory, launch session and PID to the
[performance checker](src/bin/gatekit-lab/performance.rs). Collect the
frame markers across the transition. Save the published ticket as UTF-8
JSON and one or more recent `gatekit-dev` results as UTF-8 JSON lines.

~~~text
gatekit-lab performance WORKSPACE SESSION PID --frames --duration-ms 10000 > frames.json
gatekit-lab edge receipt.json frames.json --events observations.jsonl --png shot.png
~~~

The [checker](src/bin/gatekit-lab/edge.rs) recomputes the full timing
report before looking for the previous callback and the selected copy
on the same surface. It requires consecutive frame IDs, a successful
callback on each side, a copy flag and the claimed sample counter
inside the marked capture interval. The signal must fall strictly
between the previous return and the next entry for independent
confirmation. A tie or an event inside either callback leaves the
local check incomplete. A later gap still makes `window_complete`
false. Such a run cannot serve as a complete performance pair.

With `--events` the checker also requires the matching Player identity,
profile and exact Host world leave followed by its retirement on the
same thread and counter. Without those records `host_verified` stays
false. The checker hashes the supplied files and never opens the path
inside a ticket. The output worker hashes the encoded bytes once before
atomic publication. With `--png`, the checker requires the matching
`result.trigger.png_sha256`, byte count, dimensions and RGB8 sRGB tag.
It decodes the PNG and reports the pixel digest separately. A missing
or mismatched digest fails that check. Omit `--png` for an independent
timing check with `png_verified=false`. Inspect the separately retained
PNG for scene content.

### Relate developer observations to captured frames

In one developer session record a timed PNG series and save the output
from [gatekit-dev](../host/TRACE.md#capture-from-the-game) as UTF-8
JSON lines. Include at least one `{"op":"results"}` response taken while
the relevant events are still in the recent window. For an optional
callback comparison, collect overlapping [presentation markers](#capture-the-first-eligible-scan)
from the same launch and renderer.

~~~text
gatekit-lab correlate path/to/manifest.json observations.jsonl --pixels
gatekit-lab correlate path/to/manifest.json observations.jsonl --event Drawn --timing frames.json
gatekit-lab correlate path/to/manifest.json observations.jsonl --event mark --timing frames.json --require-first
~~~

The [correlator](src/bin/gatekit-lab/correlate.rs) checks the recorded
schedule and requires distinct, increasing frame IDs on one surface
generation. Each sample needs the selected profile ID, 32-hex Player
session, PID, process creation FILETIME and executable digest. The
manifest also records the outer launch session and renderer. Offline
replays and mixed identities are rejected. The optional `--pixels` check
decodes the numbered PNGs beside the manifest. Without that option the
command checks metadata only. Preserve both input hashes.

Read the signed source offsets in 100 ns units. A negative value precedes
the observation. Equal counter readings establish no order. Separate
`missed_slots` in the requested schedule from `unsampled_frame_ids`
between available images. The tool counts repeated records in overlapping
result windows once. A sequence number reused with conflicting data is
invalid. `qpc_reorders` counts decreases in source time across delivery
order. Check `dropped` and `command_errors`. A bounded results window
can omit earlier events even with zero dropped work.

With the `frame-research` feature, `--timing` also verifies the saved
marker report. It requires the same launch and workspace and a complete
callback sequence with at least one matching sampled frame. For each
overlap the copy stamp must fall between callback entry and forwarding.
`callback_at_or_after` identifies the first recorded forwarding time at
or after the observation within the covered range. Its `sample` is null
when that callback has no image in the series. The callback and source
times can straddle the observation. None of these timestamps establishes
the first visible game change or the scan-out time.

`first_eligible` asks a stricter question. Did the PNG series include
the first observed presentation callback beginning after the event?
Require the event stamp strictly between the previous callback's return
and the next one's entry on the same surface generation. Without both
neighbors the event is `outside_window`. An event inside a callback or
exactly on a boundary reports `inside_callback` or `same_counter`.
`missing_sample` means that the first candidate has no matching frame
in this series. A recorded world change or retirement of the selected
instance can invalidate the association. Equipment transitions require
an object token and the equipment world generation.

Use `--require-first` to decode the numbered PNGs and fail unless every
selected event has status `matched`. The JSON retains each result even
on a mismatch. This is a retrospective check of delivered observations
and recorded callbacks only. Work lost before observation, changes
outside the recent snapshots and renderer calls skipped before the
instrumented phase remain unknown. Verify the appearance independently.

### Signals

| Producer | Eligible format and space pairs |
| --- | --- |
| Vulkan | Formats 58 and 64 with space 1000104008 for HDR10. Space 0 for SDR formats 37, 43, 44, 50, 58 and 64. |
| DX11 | Format 24 and space 12 require the verified BG3 image, active HDR flags and valid HDR10 metadata for this chain. Formats 28, 29, 87, 88, 91 and 93 use the SDR default with HDR inactive. Format 24 and space 0 require the qualified ten-bit declaration pair and inactive HDR. |
| Windows Graphics Capture | FP16 linear scRGB with the matched output mode. Use the target's SDR white multiplier on HDR, 1 on SDR and wide-gamut SDR. Composite premultiplied color over black. Reject nonfinite input. |
| PrintWindow | Limited BGRX8 client preview. Ignore unused alpha. Verify that a paint occurred without rejecting a painted black image. Source freshness and original range remain unverified. |

For WGC, require the [physical client rectangle](src/capture/color/window.rs)
to fit entirely inside one monitor. Windows can return a monitor for a
partial intersection. Its white setting cannot describe a split client.
Resolve the GDI source against the active paths before and after sampling.
Reuse the enumeration buffers and read the current mode and white every
time. An unreadable source name, multiple targets for a cloned source,
missing physical coordinates or an ambiguous mode can leave only a
limited paint preview.

Use the DWM frame relative to the client origin when the capture item
includes borders. Check its dimensions against ContentSize and exclude
all non-client pixels. Discard a read spanning a change of origin,
framing, visibility, DPI, output or white level. A move within one output
between requests can reuse the pool if the relative framing is unchanged.
An observed change of visibility, minimization, DWM cloaking, DPI, framing
or display reopens source selection on the same HWND, even after an
initial pool creation failure. An unchanged failure does not start an
allocation loop. These checks sample window state at acquisition time.
They cannot detect a transition reversed between observations. Losing
a running pool retires it. A generation or source change ends a series
before appending a frame with a different interpretation.

In SDR and wide-gamut SDR, `scrgb_white` is 1 and `sdr_white_nits` is
null because the reference is display-relative. In HDR, the Windows
white level sets both values. The renderers use their own declared
signal before any compositor adjustment.

The [reference fixtures](src/capture/bridge/references.rs) pass HDR10
PQ triples through both packed Vulkan layouts and DXGI. A short flash
changes two pixels while the reference patch stays fixed. The fixture
checks output codes against double-precision values and decodes both
numbered PNGs and the composited GIF. Its palette fits within 256
colors so any difference would expose a sample or transfer mismatch.
This fixture cannot establish palette error in a high-color scene.

The [packed converter](src/capture/packed.rs) decodes full-range PQ with a reusable table, divides absolute light by 203 cd/m² and converts BT.2020 to linear BT.709. Filter in linear light. Compress out-of-gamut channels toward an equal-luminance neutral. For HDR, preserve a maximum channel up to 0.65. Above that, map the maximum `x` to `0.65 + 0.35 × (x − 0.65) / (x − 0.30)` with a common gain for all channels. The [window converter](src/capture/color.rs) uses the same shoulder on HDR. A normalized HDR white of 1.0 becomes 0.825, about 234 in sRGB8. Full-size opaque SDR white must remain 255. Keep the exposure fixed through a clip.

The [encoder](src/capture.rs) writes RGB8 PNG with an [sRGB tag](https://www.w3.org/TR/png-3/#11sRGB). A two-job queue separates collection from frame publication. Retained RGB or losslessly compressed samples feed the [GIF encoder](src/capture/animation.rs) before any JPEG loss. One palette covers the clip. Consecutive identical indexed images share a delay, and changed rectangles preserve the surrounding pixels. Round cumulative boundaries to [GIF centiseconds](https://www.w3.org/Graphics/GIF/spec-gif89a.txt), including the final hold.

### Output lifetime

A request rechecks the pinned process and the session receipt after
reserving its output slot. The lease covers collection and publication.
Queued acquisitions check the process handle before inspecting the
renderer or window. An already acquired image can finish encoding after
the game exits. The independent incident observer can also retain the
last complete image.

The [streaming publisher](../session/src/publication.rs) writes each requested still,
numbered frame, GIF and manifest into a unique sibling file. It syncs the
bytes, verifies the staged object and moves it into place without replacing
another file. GIF encoding streams into the stage. A failed write or name
collision retires only the owned staging handle. Forced process exit can
leave a sibling temporary file but cannot expose incomplete bytes at the
final name. Publication is per file. A recording directory with completed
frames can survive interruption before its manifest is available.

Private renderer records and incident folders use stricter directory
pins that exclude rename. The [exclusive writer](../session/src/paths.rs)
marks a new file for deletion before writing bytes and cancels deletion
after sync. A failure between creation and the first disposition call can
leave an empty internal file. Validate the contents before accepting it.

### Offline acceptance checks

From the workspace run

```text
cargo test --locked --offline -p gatekit-game -p gatekit-session -p gatekit-vulkan-canary --lib capture::
cargo test --locked --offline -p gatekit-host --lib player::dx11::
cargo test --locked --offline -p gatekit-game --bin gatekit-lab
```

The [color fixtures](src/capture/bridge/references.rs) decode the PNG
output and check its sRGB tag. They cover the full eight-bit opaque
ramps in both channel orders. For HDR10, compare both packed orders
against a separate double-precision reference at all 1,024 codes on
neutral, red, green, blue and mixed ramps. Allow one sRGB8 level of
rounding. The [window tests](src/capture/color.rs) vary the declared
display mode, SDR white and FP16 samples independently. These checks
do not establish physical monitor behavior, Auto HDR output, or
continuity during live mode changes.

The [animation fixtures](src/capture/tests.rs) exercise all 256 palette
entries, holds, sub-tick samples, flashes, cuts, fades and a static HUD.
The [replay checker](src/bin/gatekit-lab/replay.rs) requires complete LZW
streams, opaque rectangles within the canvas, one palette and an
infinite loop. A duration longer than 65,535 centiseconds can continue
across an extra rectangle only when the first delay is maximal and
the pixels remain unchanged. Retain each PNG when comparing timing
and per-channel errors against a real recording.

The [Vulkan dispatch fixtures](../vulkan-canary/src/capture/transfer.rs)
simulate a timeout and device loss. A timeout leaves a transfer pending.
For resource lifetimes, [device loss](https://docs.vulkan.org/spec/latest/chapters/devsandqueues.html#devsandqueues-lost-device)
on [queue submission](https://docs.vulkan.org/refpages/latest/refpages/source/vkQueueSubmit.html)
has the same effect as successful submission. Keep that slot until
device teardown and propagate the failure through the [present
result](../vulkan-canary/src/capture.rs) to prevent reuse of its waits.
On a lost device during [fence wait](https://docs.vulkan.org/refpages/latest/refpages/source/vkWaitForFences.html),
retire the active generation. A [mapping failure](https://docs.vulkan.org/refpages/latest/refpages/source/vkMapMemory.html)
following a completed fence alone does not establish device loss.
These fixtures cannot identify the cause of a driver failure in BG3.

### CPU reference checks

The [AVX2 path](src/capture/packed/avx2.rs) handles complete eight-pixel groups on packed eight-bit SDR and both ten-bit signals. Runtime dispatch keeps the scalar filter for other CPUs and tail pixels. Check both component orders, padded and inverted rows, the histogram, peaks, over-white count and per-channel differences against the scalar implementation. A change in floating-point summation order permits up to one sRGB8 code value on the HDR fixture. The full-size opaque SDR8 check remains byte-exact.

Run the conversion and transport checks separately in release mode.
These fixtures exercise CPU work and shared memory. Measure the live
renderer cost independently with [matched controls](../../design/runtime.md#performance-and-author-effort).

~~~text
cargo test --locked --offline --release -p gatekit-game --lib capture::bridge::tests::packed_scaling -- --ignored --nocapture
cargo test --locked --offline --release -p gatekit-session --lib idle_and_4k_transfer_cost -- --ignored --nocapture
~~~
