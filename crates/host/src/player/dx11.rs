//! DX11 Player presentation. Only the image-qualified renderer slot
//! belongs to this binding. DXGI and Direct3D dispatch tables stay intact.
use crate::player::slot::exchange;
mod console;
mod declaration;
mod timer;
use declaration::{Declaration, Dxgi};
use gatekit_capture::surface::{DXGI_PQ, DXGI_RGB10A2, Format, HDR_FLAGS, hdr_active};
use gatekit_sdk::bindings::{ATTACH, DETACH, OK, REJECTED, UNCERTAIN, VERIFY, VERIFY_GONE};
use gatekit_session::capture::transport::{Presentation, Publisher, Transfer, timing};
use serde_json::json;
use std::{
    ffi::c_void,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicU64, AtomicUsize, Ordering::*},
    },
    time::Instant,
};
use std::{
    sync::{Arc, atomic::AtomicBool, mpsc},
    thread,
};
use windows::{
    Win32::Graphics::{
        Direct3D11::*,
        Dxgi::{Common::DXGI_SAMPLE_DESC, DXGI_ERROR_WAS_STILL_DRAWING, IDXGISwapChain},
    },
    core::Interface,
};
use windows_sys::Win32::System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId};

pub const KEY: u64 = u64::from_le_bytes(*b"DX11PRES");
pub const IMAGE: [u8; 32] = [
    0x96, 0xc7, 0x70, 0x45, 0xbd, 0x06, 0xac, 0xf4, 0x82, 0x1a, 0x0e, 0x3c, 0x7a, 0x44, 0x93, 0x8b,
    0x51, 0xad, 0xba, 0x19, 0xb4, 0x1d, 0x69, 0x62, 0x89, 0x69, 0x38, 0x78, 0x17, 0x7c, 0x27, 0x91,
];
pub const OFFSET: u32 = 0x058ef510;
const PRESENT: usize = 0x04090c70;
const SWAPCHAIN: usize = 0x43a8;
const RENDERER_TABLE: usize = OFFSET as usize - 0x48;
const HDR_METADATA: usize = 0x43bc;
type Present = unsafe extern "system" fn(*mut c_void, u8);
static NEXT: AtomicUsize = AtomicUsize::new(0);
static NEXT_SURFACE: AtomicU64 = AtomicU64::new(1);
static STATE: Mutex<Option<Renderer>> = Mutex::new(None);
static PUBLISHER: OnceLock<Publisher> = OnceLock::new();

/// # Safety
/// Called by the managed binding registry for the pinned Player image.
/// The host must remain loaded until the process has stopped renderer calls.
pub unsafe extern "C" fn adapter(key: u64, generation: u64, action: u32) -> i32 {
    if key != KEY || generation != 0 {
        return REJECTED;
    }
    let Ok(mut state) = STATE.lock() else {
        return UNCERTAIN;
    };
    if action == ATTACH && state.is_none() && PUBLISHER.get().is_none() {
        // Plan::read verifies both this executable and SDL against the
        // pinned build before any renderer address can be interpreted.
        let Ok(publisher) = Publisher::open("dx11") else {
            return REJECTED;
        };
        if PUBLISHER.set(publisher).is_err() {
            return UNCERTAIN;
        }
    }
    if PUBLISHER.get().is_none() {
        return REJECTED;
    }
    let base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
    if base == 0 {
        return UNCERTAIN;
    }
    let expected = base + PRESENT;
    let hook = observe as *const () as usize;
    // The module claim and pinned executable identify this exact table.
    let slot = unsafe { &*((base + OFFSET as usize) as *const AtomicUsize) };
    let value = slot.load(Acquire);
    match action {
        ATTACH if state.is_none() && value == expected => {
            let Ok(worker) = CopyWorker::new() else {
                return REJECTED;
            };
            NEXT.store(expected, Release);
            let status = unsafe { exchange(slot, expected, hook) };
            if status == OK {
                *state = Some(Renderer {
                    dxgi: Dxgi::identify(),
                    worker,
                    surface: None,
                    generation: 0,
                    frame: 0,
                    console: console::Console::default(),
                    staging: Staging::default(),
                    timer: None,
                });
            }
            status
        }
        VERIFY if state.is_some() && value == hook => OK,
        DETACH if state.is_some() && value == hook => {
            if !state.as_mut().unwrap().worker.recycle() {
                return REJECTED;
            }
            let status = unsafe { exchange(slot, hook, expected) };
            if status == OK
                && let Some(renderer) = state.take()
            {
                PUBLISHER.get().unwrap().withdraw(renderer.generation);
                // Releasing COM references leaves D3D11 responsible for
                // deferred destruction of any still-submitted resources.
                drop(renderer);
            }
            status
        }
        VERIFY_GONE if state.is_none() && value == expected => OK,
        ATTACH => REJECTED,
        _ => UNCERTAIN,
    }
}

unsafe extern "system" fn observe(owner: *mut c_void, present: u8) {
    let next = NEXT.load(Acquire);
    let mut mapped = false;
    let mut observation = None;
    if present != 0 && !owner.is_null() {
        (mapped, observation) = std::panic::catch_unwind(|| {
            let mut observation = None;
            if let Ok(mut state) = STATE.try_lock()
                && let Some(renderer) = state.as_mut()
                && let Some(publisher) = PUBLISHER.get()
            {
                if super::CLOSED.load(Acquire) {
                    // A busy lease can prevent detach. Late presentations
                    // may recycle that lease, never admit a new transfer.
                    renderer.worker.recycle();
                    return (false, None);
                }
                renderer.frame = renderer.frame.wrapping_add(1);
                let mark = publisher.timing();
                let entry = publisher.presentation();
                if mark.is_none() && renderer.timer.take().is_some() {
                    for slot in renderer.staging.0.iter_mut().flatten() {
                        slot.queries = None;
                    }
                }
                if !renderer.worker.begin_frame() {
                    renderer.console.lost(owner as usize);
                    return (false, None);
                }
                // The original wrapper checks DL and this borrowed interface
                // immediately before invoking swapchain->Present.
                unsafe {
                    let raw = owner
                        .cast::<u8>()
                        .add(SWAPCHAIN)
                        .cast::<*mut c_void>()
                        .read();
                    if let Some(chain) = IDXGISwapChain::from_raw_borrowed(&raw) {
                        if renderer
                            .before(owner, chain, publisher, entry, mark)
                            .is_err()
                        {
                            renderer.console.lost(owner as usize);
                            renderer.retire(publisher);
                        } else if let (Some(mark), Some(surface)) = (mark, renderer.surface) {
                            let generation = renderer.generation;
                            let frame = renderer.frame;
                            let copied =
                                renderer.staging.0.iter().flatten().any(|s| {
                                    s.pending.as_ref().is_some_and(|(t, _)| t.frame == frame)
                                });
                            observation = Some((publisher, mark, generation, frame, copied));
                            if let Ok(device) = chain.GetDevice::<ID3D11Device>()
                                && surface.device == device.as_raw() as usize
                            {
                                renderer
                                    .timer
                                    .get_or_insert_default()
                                    .sample(&device, publisher, mark, generation, frame);
                            }
                        }
                        return (renderer.worker.mapped.is_some(), observation);
                    } else {
                        renderer.console.lost(owner as usize);
                        renderer.retire(publisher);
                    }
                }
            }
            (false, None)
        })
        .unwrap_or_default();
    }
    // NEXT is installed before the release CAS. Never swallow a game call,
    // including one that raced with verified slot restoration.
    let call = observation.as_ref().map(|_| timing::stamp());
    unsafe {
        std::mem::transmute::<usize, Present>(next)(owner, present);
    }
    if let (Some((publisher, mark, generation, frame, copied)), Some(call)) = (observation, call) {
        mark.finish(publisher, generation, frame, call, copied, true);
    }
    if mapped
        && let Ok(mut state) = STATE.try_lock()
        && let Some(renderer) = state.as_mut()
    {
        renderer.worker.recycle();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Surface {
    renderer: usize,
    chain: usize,
    buffer: usize,
    device: usize,
    owner: u32,
    width: u32,
    height: u32,
    format: i32,
    samples: u32,
    space: i32,
    metadata: Option<[u8; 28]>,
}

struct Renderer {
    dxgi: Option<Dxgi>,
    surface: Option<Surface>,
    generation: u64,
    frame: u64,
    console: console::Console,
    staging: Staging,
    timer: Option<timer::Timers>,
    worker: CopyWorker,
}

fn valid_metadata(meta: &[u8; 28]) -> bool {
    let mut xy = [[0u16; 2]; 4];
    for (pair, bytes) in xy.iter_mut().zip(meta[..16].as_chunks::<4>().0) {
        *pair = [
            u16::from_le_bytes([bytes[0], bytes[1]]),
            u16::from_le_bytes([bytes[2], bytes[3]]),
        ];
        if pair[0] == 0 || pair[1] == 0 || u32::from(pair[0]) + u32::from(pair[1]) > 50_000 {
            return false;
        }
    }
    let peak = u32::from_le_bytes(meta[16..20].try_into().unwrap());
    let black = u32::from_le_bytes(meta[20..24].try_into().unwrap());
    let cll = u16::from_le_bytes([meta[24], meta[25]]);
    let fall = u16::from_le_bytes([meta[26], meta[27]]);
    xy[0] != xy[1]
        && xy[1] != xy[2]
        && xy[0] != xy[2]
        && black < peak
        && peak <= 100_000_000
        && (cll == 0 || fall <= cll)
}

fn space(
    format: i32,
    flags: [u8; 2],
    metadata: Option<&[u8; 28]>,
    declared: Declaration,
) -> Option<i32> {
    // Without a successful DXGI declaration a ten-bit texture does not
    // identify PQ or its primary colors. Avoid guessing from monitor state.
    if flags[0] == 0 {
        let layout = Format::dxgi(format.into(), 0)?;
        return (!layout.ten() || declared == Declaration::Space(0)).then_some(0);
    }
    // In this image the wrapper's owner records successful
    // SetColorSpace1(12) and HDR10 metadata only on the active path.
    (format == DXGI_RGB10A2
        && hdr_active(flags)
        && metadata.is_some_and(valid_metadata)
        && (declared == Declaration::Unknown || declared == Declaration::Space(DXGI_PQ as u32)))
    .then_some(DXGI_PQ)
}

impl Renderer {
    fn retire(&mut self, publisher: &Publisher) {
        publisher.withdraw(self.generation);
        self.surface = None;
        self.staging = Staging::default();
        self.timer = None;
    }

    unsafe fn before(
        &mut self,
        owner: *mut c_void,
        chain: &IDXGISwapChain,
        publisher: &Publisher,
        entry: Presentation<'_>,
        mark: Option<timing::Mark>,
    ) -> windows::core::Result<()> {
        let panel = self.console.enabled();
        if !panel
            && self
                .surface
                .is_some_and(|s| s.renderer == owner as usize && s.chain == chain.as_raw() as usize)
            && self.staging.oldest().is_none()
            && mark.is_none()
            && !entry.requested()
        {
            return Ok(());
        }
        unsafe {
            let table = NEXT.load(Acquire) - PRESENT + RENDERER_TABLE;
            let base = owner.cast::<u8>();
            let valid = || {
                base.cast::<usize>().read_volatile() == table
                    && base.add(SWAPCHAIN).cast::<*mut c_void>().read_volatile() == chain.as_raw()
            };
            if !valid() {
                self.console.lost(owner as usize);
                self.retire(publisher);
                return Ok(());
            }
            let panel = panel && self.console.primary(owner as usize, chain);
            let buffer: ID3D11Texture2D = chain.GetBuffer(0)?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            buffer.GetDesc(&mut desc);
            let flags = base.add(HDR_FLAGS).cast::<[u8; 2]>().read_volatile();
            let metadata = (desc.Format.0 == DXGI_RGB10A2 && hdr_active(flags))
                .then(|| base.add(HDR_METADATA).cast::<[u8; 28]>().read_volatile());
            let declaration = || {
                if desc.Format.0 == DXGI_RGB10A2 {
                    declaration::observe(self.dxgi.as_ref(), chain)
                } else {
                    Declaration::Unknown
                }
            };
            let declared = declaration();
            let Some(space) = space(desc.Format.0, flags, metadata.as_ref(), declared) else {
                self.console.lost(owner as usize);
                self.retire(publisher);
                publisher.unavailable(desc.Format.0 as u32);
                return Ok(());
            };
            if desc.ArraySize != 1 || desc.MipLevels != 1 || desc.Width == 0 || desc.Height == 0 {
                self.console.lost(owner as usize);
                self.retire(publisher);
                return Ok(());
            }
            let device = buffer.GetDevice()?;
            if !valid()
                || declared != declaration()
                || base.add(HDR_FLAGS).cast::<[u8; 2]>().read_volatile() != flags
                || metadata
                    .is_some_and(|m| base.add(HDR_METADATA).cast::<[u8; 28]>().read_volatile() != m)
            {
                self.console.lost(owner as usize);
                self.retire(publisher);
                return Ok(());
            }
            let surface = Surface {
                renderer: owner as usize,
                chain: chain.as_raw() as usize,
                buffer: buffer.as_raw() as usize,
                device: device.as_raw() as usize,
                owner: GetCurrentThreadId(),
                width: desc.Width,
                height: desc.Height,
                format: desc.Format.0,
                samples: desc.SampleDesc.Count,
                space,
                metadata,
            };
            // Composite before any capture submission, even when there is
            // no request or the full buffer exceeds the staging budget.
            if panel {
                self.console.present(surface, &device, &buffer);
            }
            if desc.Width > 8192 || desc.Height > 8192 || desc.Width * desc.Height > 4096 * 2160 {
                self.retire(publisher);
                return Ok(());
            }
            if self.surface != Some(surface) {
                self.retire(publisher);
                // Keep the old mapping alive without allocating a third
                // staging resource across a resize or device replacement.
                if self.worker.mapped.is_some() {
                    return Ok(());
                }
                // A binding may be detached and installed again in the same Player.
                self.generation = NEXT_SURFACE.fetch_add(1, Relaxed);
                self.surface = Some(surface);
            }
            if let Some(slot) = self.staging.mappable(&self.worker) {
                let ctx = device.GetImmediateContext()?;
                slot.complete(&ctx, surface, &mut self.worker)?;
            }
            // The worker can still be reading the previous mapping on
            // this same Present. Only submit to a different, idle texture.
            let Some(place) = self.staging.available(&self.worker) else {
                return Ok(());
            };
            let Some(transfer) =
                entry.claim(self.generation, self.frame, [desc.Width, desc.Height])
            else {
                return Ok(());
            };
            if transfer.size != [desc.Width, desc.Height] {
                transfer.decline_extent([desc.Width, desc.Height]);
                return Ok(());
            }
            let start = Instant::now();
            let slot = match place {
                Some(s) => s,
                None => place.insert(Slot::new(&device, desc)?),
            };
            let ctx = device.GetImmediateContext()?;
            if let Some(mark) = mark {
                if slot.queries.is_none() {
                    slot.queries = timer::CopyQueries::new(&device);
                }
                if let Some(queries) = slot.queries.as_mut() {
                    queries.begin(&ctx, mark);
                }
            }
            if let Some(resolved) = &slot.resolved {
                ctx.ResolveSubresource(resolved, 0, &buffer, 0, desc.Format);
                ctx.CopyResource(&slot.staging, resolved);
            } else {
                ctx.CopyResource(&slot.staging, &buffer);
            }
            if let Some(queries) = slot.queries.as_ref().filter(|_| mark.is_some()) {
                queries.end(&ctx);
            }
            ctx.End(&slot.event);
            slot.pending = Some((transfer, start.elapsed().as_micros() as u64));
        }
        Ok(())
    }
}

#[derive(Default)]
struct Staging([Option<Slot>; 2]);
impl Staging {
    fn mappable(&mut self, worker: &CopyWorker) -> Option<&mut Slot> {
        // The CPU reader owns one mapping at a time. Its texture stays
        // excluded from available() until the context owner unmaps it.
        if worker.mapped.is_some() {
            return None;
        }
        self.oldest()
    }
    fn oldest(&mut self) -> Option<&mut Slot> {
        self.0
            .iter_mut()
            .flatten()
            .filter(|s| s.pending.is_some())
            .min_by_key(|s| s.pending.as_ref().unwrap().0.frame)
    }

    fn available(&mut self, worker: &CopyWorker) -> Option<&mut Option<Slot>> {
        self.0.iter_mut().find(|place| {
            place.as_ref().is_none_or(|s| {
                s.pending.is_none()
                    && worker
                        .mapped
                        .as_ref()
                        .is_none_or(|mapping| mapping.texture.as_raw() != s.staging.as_raw())
            })
        })
    }
}

struct Slot {
    queries: Option<timer::CopyQueries>,
    staging: ID3D11Texture2D,
    resolved: Option<ID3D11Texture2D>,
    event: ID3D11Query,
    pending: Option<(Transfer, u64)>,
}

fn finished(ctx: &ID3D11DeviceContext, event: &ID3D11Query) -> windows::core::Result<bool> {
    // Preserve S_FALSE (pending), which the Result<()> wrapper loses.
    let status = unsafe {
        (ctx.vtable().GetData)(
            ctx.as_raw(),
            event.as_raw(),
            std::ptr::null_mut(),
            0,
            D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32,
        )
    };
    status.ok()?;
    Ok(status.0 == 0)
}

impl Slot {
    unsafe fn new(
        device: &ID3D11Device,
        desc: D3D11_TEXTURE2D_DESC,
    ) -> windows::core::Result<Self> {
        let texture = D3D11_TEXTURE2D_DESC {
            Width: desc.Width,
            Height: desc.Height,
            MipLevels: 1,
            ArraySize: 1,
            Format: desc.Format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            ..Default::default()
        };
        unsafe {
            let mut staging = None;
            device.CreateTexture2D(&texture, None, Some(&mut staging))?;
            let mut resolved = None;
            if desc.SampleDesc.Count > 1 {
                let single = D3D11_TEXTURE2D_DESC {
                    Usage: D3D11_USAGE_DEFAULT,
                    CPUAccessFlags: 0,
                    ..texture
                };
                device.CreateTexture2D(&single, None, Some(&mut resolved))?;
            }
            let mut event = None;
            device.CreateQuery(
                &D3D11_QUERY_DESC {
                    Query: D3D11_QUERY_EVENT,
                    MiscFlags: 0,
                },
                Some(&mut event),
            )?;
            Ok(Self {
                queries: None,
                staging: staging.unwrap(),
                resolved,
                event: event.unwrap(),
                pending: None,
            })
        }
    }

    unsafe fn complete(
        &mut self,
        ctx: &ID3D11DeviceContext,
        surface: Surface,
        worker: &mut CopyWorker,
    ) -> windows::core::Result<()> {
        let start = Instant::now();
        unsafe {
            if !finished(ctx, &self.event)? {
                return Ok(());
            }
            let mut data = D3D11_MAPPED_SUBRESOURCE::default();
            match ctx.Map(
                &self.staging,
                0,
                D3D11_MAP_READ,
                D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
                Some(&mut data),
            ) {
                Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => return Ok(()),
                result => result?,
            }
            let (transfer, submit_us) = self.pending.take().unwrap();
            if let Some(queries) = self.queries.as_mut() {
                queries.complete(ctx, &transfer);
            }
            worker.submit(
                ctx,
                &self.staging,
                CopyJob {
                    transfer,
                    submit_us,
                    surface,
                    map_us: start.elapsed().as_micros() as u64,
                    data: data.pData as usize,
                    pitch: data.RowPitch as usize,
                },
            );
        }
        Ok(())
    }
}

// Only the render owner calls Map/Unmap. A bounded CPU worker reads the
// mapped bytes while this lease keeps the texture and its context alive.
struct Mapping {
    context: ID3D11DeviceContext,
    texture: ID3D11Texture2D,
    owner: u32,
}

struct CopyJob {
    transfer: Transfer,
    surface: Surface,
    submit_us: u64,
    map_us: u64,
    data: usize,
    pitch: usize,
}

struct CopyWorker {
    sender: Option<mpsc::SyncSender<CopyJob>>,
    handle: Option<thread::JoinHandle<()>>,
    busy: Arc<AtomicBool>,
    mapped: Option<Mapping>,
}

impl CopyWorker {
    fn begin_frame(&mut self) -> bool {
        // A CPU copy can outlive a short frame. The same context owner
        // may still record timers and submit to a different texture.
        self.recycle()
            || self
                .mapped
                .as_ref()
                .is_some_and(|mapping| mapping.owner == unsafe { GetCurrentThreadId() })
    }
    fn new() -> std::io::Result<Self> {
        let (sender, receiver) = mpsc::sync_channel::<CopyJob>(1);
        let busy = Arc::new(AtomicBool::new(false));
        let flag = busy.clone();
        let handle=thread::Builder::new().name("dx11-readback".into()).spawn(move||{
            while let Ok(job)=receiver.recv(){
                let CopyJob{transfer,surface,submit_us,map_us,data,pitch}=job;
                let header=json!({"source":"DXGI swapchain","format":surface.format,"space":surface.space,
                    "declaration":match (surface.space, surface.format) {
                        (DXGI_PQ, _) => "BG3 HDR10 active after SetColorSpace1 and SetHDRMetaData",
                        (0, DXGI_RGB10A2) => "DXGI ten-bit SDR declaration pair verified against BG3 HDR state",
                        _ => "DXGI SDR default",
                    },
                    "hdr10_metadata":surface.metadata,"copy_worker":true,"samples":surface.samples,
                    "submit_us":submit_us,"map_us":map_us,"row_pitch":pitch});
                // submit retains both COM objects until recycle observes the
                // release below. No driver or context calls run on this thread.
                let _=unsafe{transfer.finish_pitched(header,data as *const u8,pitch)};
                flag.store(false,Release);
            }
        })?;
        Ok(Self {
            sender: Some(sender),
            handle: Some(handle),
            busy,
            mapped: None,
        })
    }

    unsafe fn submit(
        &mut self,
        ctx: &ID3D11DeviceContext,
        texture: &ID3D11Texture2D,
        job: CopyJob,
    ) {
        self.mapped = Some(Mapping {
            context: ctx.clone(),
            texture: texture.clone(),
            owner: job.surface.owner,
        });
        self.busy.store(true, Release);
        if self.sender.as_ref().unwrap().try_send(job).is_err() {
            self.busy.store(false, Release);
            self.recycle();
        }
    }

    fn recycle(&mut self) -> bool {
        if let Some(mapping) = &self.mapped {
            if self.busy.load(Acquire) || mapping.owner != unsafe { GetCurrentThreadId() } {
                return false;
            }
            unsafe {
                mapping.context.Unmap(&mapping.texture, 0);
            }
            self.mapped = None;
        }
        true
    }
}

impl Drop for CopyWorker {
    fn drop(&mut self) {
        drop(self.sender.take());
        // DETACH requires recycle() first. The idle receiver owns no
        // borrowed bytes and exits on disconnect without a render-thread join.
        if self.mapped.is_none() {
            return;
        }
        // Preserve the lease on exceptional teardown with a live copy.
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        self.recycle();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warp_event_and_staging_preserve_pitched_pixels() -> Result<(), Box<dyn std::error::Error>> {
        use std::{thread, time::Duration};
        use windows::Win32::{
            Foundation::HMODULE,
            Graphics::{Direct3D::D3D_DRIVER_TYPE_WARP, Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM},
        };
        let (publisher, receiver) = timing::fixture()?;
        let recorder = timing::Recorder::acquire(&receiver, 5000, false)?;
        let mut timestamps = timer::Timers::default();
        assert!(publisher.claim(1, 1).is_none());
        let (mut device, mut context) = (None, None);
        // The software device has no swapchain or visible window. Flush
        // substitutes for Present only in this off-screen test.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
            let (dev, ctx) = (device.unwrap(), context.unwrap());
            let desc = D3D11_TEXTURE2D_DESC {
                Width: 3,
                Height: 2,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                ..Default::default()
            };
            let bytes = std::array::from_fn::<_, 24, _>(|v| v as u8);
            let initial = D3D11_SUBRESOURCE_DATA {
                pSysMem: bytes.as_ptr().cast(),
                SysMemPitch: 12,
                SysMemSlicePitch: 24,
            };
            let mut src = None;
            dev.CreateTexture2D(&desc, Some(&initial), Some(&mut src))?;
            let src = src.unwrap();
            let surface = Surface {
                renderer: 0,
                metadata: None,
                chain: 0,
                buffer: 0,
                device: 0,
                owner: GetCurrentThreadId(),
                width: 3,
                height: 2,
                format: 28,
                samples: 1,
                space: 0,
            };
            let mut slot = Slot::new(&dev, desc)?;
            slot.queries = timer::CopyQueries::new(&dev);
            let mut worker = CopyWorker::new()?;
            for frame in 2..=3 {
                let mark = publisher.timing().unwrap();
                timestamps.sample(&dev, &publisher, mark, 1, frame);
                thread::scope(|scope| {
                    let reader = scope.spawn(|| receiver.read(3, 2, false));
                    let end = Instant::now() + Duration::from_secs(2);
                    let transfer = loop {
                        if let Some(t) = publisher.claim(1, frame) {
                            break t;
                        }
                        assert!(Instant::now() < end);
                        thread::yield_now();
                    };
                    slot.queries.as_mut().unwrap().begin(&ctx, mark);
                    ctx.CopyResource(&slot.staging, &src);
                    slot.queries.as_ref().unwrap().end(&ctx);
                    ctx.End(&slot.event);
                    ctx.Flush();
                    slot.pending = Some((transfer, 0));
                    while slot.pending.is_some() {
                        slot.complete(&ctx, surface, &mut worker).unwrap();
                        assert!(Instant::now() < end);
                        thread::yield_now();
                    }
                    let (pixels, meta) = reader.join().unwrap().unwrap();
                    while !worker.recycle() {
                        assert!(Instant::now() < end);
                        thread::yield_now();
                    }
                    assert_eq!(meta["copy_worker"], true);
                    assert_eq!(meta["consumer_copy_us"], 0);
                    assert_eq!(pixels, bytes);
                    assert_eq!(meta["frame"], frame);
                    assert_eq!(meta["source"], "DXGI swapchain");
                });
                mark.finish(&publisher, 1, frame, timing::stamp(), true, true);
            }
            let events = recorder.finish()?;
            assert_eq!(events.rows.iter().filter(|row| row[0] == 1).count(), 2);
            assert_eq!(
                events
                    .rows
                    .iter()
                    .filter(|row| row[0] == 576 && f64::from_bits(row[6]) > 0.)
                    .count(),
                2
            );
            assert!(
                events
                    .rows
                    .iter()
                    .any(|row| row[0] == 320 && row[3] == 2 && row[6] == 3)
            );
            // Present N+1 polls the event for N, hands its mapping to
            // the worker and queues N+1 without first unmapping N.
            thread::scope(|scope| {
                use gatekit_session::capture::{
                    Schedule,
                    transport::{Advance, Read},
                };
                let consumer = scope.spawn(|| {
                    let when = Instant::now();
                    let mut advance = Advance::default();
                    for frame in 4..=5 {
                        let timing = Schedule {
                            when,
                            drain_only: false,
                            next: (frame == 4).then_some(when),
                            bounds: None,
                        };
                        receiver
                            .with_pixels(
                                3,
                                2,
                                Read::Series(timing, &mut advance),
                                |pixels, meta| {
                                    assert_eq!(meta["frame"], frame);
                                    assert_eq!(meta["prefetched"], frame == 5);
                                    if frame == 4 {
                                        assert_eq!(pixels, bytes)
                                    } else {
                                        assert_eq!(pixels, &[77; 24])
                                    }
                                    Ok(())
                                },
                            )
                            .unwrap();
                    }
                });
                let end = Instant::now() + Duration::from_secs(2);
                let claim = |frame| loop {
                    if let Some(t) = publisher.claim(1, frame) {
                        break t;
                    }
                    assert!(Instant::now() < end);
                    thread::yield_now();
                };
                let complete = |staging: &mut Staging, worker: &mut CopyWorker| {
                    ctx.Flush();
                    while let Some(old) = staging.oldest() {
                        old.complete(&ctx, surface, worker).unwrap();
                        assert!(Instant::now() < end);
                        if worker.mapped.is_some() {
                            break;
                        }
                        thread::yield_now();
                    }
                };
                let recycle = |worker: &mut CopyWorker| {
                    while !worker.recycle() {
                        assert!(Instant::now() < end);
                        thread::yield_now();
                    }
                };
                let mut staging = Staging([Some(slot), None]);
                let first = staging.available(&worker).unwrap().as_mut().unwrap();
                ctx.CopyResource(&first.staging, &src);
                ctx.End(&first.event);
                first.pending = Some((claim(4), 0));
                let next = claim(5);
                complete(&mut staging, &mut worker);
                let mapped = worker.mapped.as_ref().unwrap().texture.as_raw();
                let second = staging
                    .available(&worker)
                    .unwrap()
                    .insert(Slot::new(&dev, desc).unwrap());
                assert_ne!(second.staging.as_raw(), mapped);
                let second_pixels = [77u8; 24];
                ctx.UpdateSubresource(&src, 0, None, second_pixels.as_ptr().cast(), 12, 24);
                ctx.CopyResource(&second.staging, &src);
                ctx.End(&second.event);
                second.pending = Some((next, 0));
                assert!(staging.available(&worker).is_none());
                assert!(staging.oldest().is_some());
                assert!(staging.mappable(&worker).is_none());
                recycle(&mut worker);
                assert!(staging.mappable(&worker).is_some());
                complete(&mut staging, &mut worker);
                recycle(&mut worker);
                assert!(staging.oldest().is_none());
                consumer.join().unwrap();

                // Hold one mapping across a further callback. No worker
                // job is involved, so this boundary is deterministic.
                let first = staging.0[0].as_ref().unwrap().staging.clone();
                let mut data = D3D11_MAPPED_SUBRESOURCE::default();
                ctx.Map(
                    &first,
                    0,
                    D3D11_MAP_READ,
                    D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
                    Some(&mut data),
                )
                .unwrap();
                worker.mapped = Some(Mapping {
                    texture: first.clone(),
                    context: ctx.clone(),
                    owner: GetCurrentThreadId(),
                });
                worker.busy.store(true, Release);
                assert!(worker.begin_frame());
                assert!(!worker.recycle());
                assert!(staging.mappable(&worker).is_none());
                let free = staging.available(&worker).unwrap().as_ref().unwrap();
                assert_ne!(free.staging.as_raw(), first.as_raw());
                ctx.CopyResource(&free.staging, &src);
                assert_eq!(*data.pData.cast::<u8>(), bytes[0]);
                worker.busy.store(false, Release);
                assert!(worker.begin_frame());
                assert!(worker.mapped.is_none());
            });
        }
        Ok(())
    }
    #[test]
    fn exact_image_and_unknown_signal_are_explicit() {
        let expected = IMAGE.iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert!(
            gatekit_session::STOCK_BIN
                .lines()
                .any(|s| s == format!("{expected} bg3_dx11.exe"))
        );
        let metadata = [
            0x48, 0x8a, 0x08, 0x39, 0x34, 0x21, 0xaa, 0x9b, 0x96, 0x19, 0xfc, 0x08, 0x13, 0x3d,
            0x42, 0x40, 0x80, 0x96, 0x98, 0, 1, 0, 0, 0, 0, 0, 0, 0,
        ];
        use Declaration::{Inconsistent, Space, Unknown};
        for valid in [Unknown, Space(12)] {
            assert_eq!(space(24, [1, 1], Some(&metadata), valid), Some(12));
        }
        assert_eq!(space(24, [0, 1], None, Space(0)), Some(0));
        assert_eq!(space(24, [0, 1], Some(&metadata), Space(0)), Some(0));
        for invalid in [Unknown, Inconsistent, Space(12), Space(1)] {
            assert!(space(24, [0, 1], Some(&metadata), invalid).is_none());
        }
        for invalid in [Space(0), Inconsistent, Space(1)] {
            assert!(space(24, [1, 1], Some(&metadata), invalid).is_none());
        }
        assert!(space(24, [1, 0], Some(&metadata), Unknown).is_none());
        assert!(space(24, [1, 1], Some(&[0; 28]), Space(12)).is_none());
        assert!(space(24, [1, 1], None, Unknown).is_none());
        assert!(space(10, [0, 0], None, Unknown).is_none());
        assert_eq!(space(28, [0, 0], None, Unknown), Some(0));
        assert_eq!(unsafe { adapter(KEY + 1, 0, ATTACH) }, REJECTED);
        assert_eq!(unsafe { adapter(KEY, 1, ATTACH) }, REJECTED);
    }
}
