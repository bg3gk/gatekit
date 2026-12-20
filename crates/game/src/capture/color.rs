//! Windows Graphics Capture reads only the pinned HWND. Convert before 8-bit quantization.
use super::{
    RgbImage,
    paint::Paint,
    resize::{self, Bounds},
};
pub use gatekit_session::capture::counter_time;
use serde_json::{Value, json};
use std::{
    io, thread,
    time::{Duration, Instant},
};
use windows::{
    Graphics::{
        Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem},
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
    },
    Win32::{
        Devices::Display::*,
        Foundation::{HMODULE, HWND, POINT, RECT},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_HARDWARE,
            Direct3D11::*,
            Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
            Dxgi::{
                Common::{DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC},
                DXGI_ERROR_WAS_STILL_DRAWING, IDXGIDevice,
            },
            Gdi::*,
        },
        System::WinRT::{
            Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
            Graphics::Capture::IGraphicsCaptureItemInterop,
            RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize,
        },
        UI::WindowsAndMessaging::{IsIconic, IsWindowVisible},
    },
    core::{Interface, factory},
};

#[derive(Clone, Copy, Default, Eq, PartialEq, serde::Serialize)]
struct Display {
    adapter: u64,
    target: u32,
    mode: Option<Mode>,
    bits_per_channel: Option<u32>,
    white_level: Option<u32>,
}
#[derive(Clone, Copy, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "UPPERCASE")]
enum Mode {
    Sdr,
    Wcg,
    Hdr,
}

// Windows SDK wingdi.h, DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO_2.
// This query distinguishes wide-gamut SDR composition from HDR.
#[repr(C)]
#[derive(Default)]
struct AdvancedInfo2 {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    flags: u32,
    encoding: i32,
    bits: u32,
    mode: i32,
}

fn output_mode(flags: u32, mode: i32) -> Option<Mode> {
    match (flags & 2 != 0, mode) {
        (false, 0) => Some(Mode::Sdr),
        (true, 1) => Some(Mode::Wcg),
        (true, 2) => Some(Mode::Hdr),
        _ => None,
    }
}

// Cloned targets share a GDI source name but can have distinct HDR modes
// and SDR white settings. Enumeration order cannot identify the output.
fn unique_path<'a>(
    paths: &'a [DISPLAYCONFIG_PATH_INFO],
    device: &[u16; 32],
    mut source_name: impl FnMut(&DISPLAYCONFIG_PATH_INFO) -> Option<[u16; 32]>,
) -> Option<&'a DISPLAYCONFIG_PATH_INFO> {
    let mut found = None;
    for path in paths {
        if source_name(path)? == *device && found.replace(path).is_some() {
            return None;
        }
    }
    found
}

mod window;
use window::{Snapshot, WindowKey};

// Keep bounded storage on the window worker. Never cache the answer across
// samples: a target can change brightness without changing monitor handles.
#[derive(Default)]
struct DisplayBuffers {
    paths: Vec<DISPLAYCONFIG_PATH_INFO>,
    modes: Vec<DISPLAYCONFIG_MODE_INFO>,
}

fn display(client: &RECT, buffers: &mut DisplayBuffers) -> Option<Display> {
    unsafe {
        let mut m = MONITORINFOEXW::default();
        m.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        let mon = MonitorFromRect(client, MONITOR_DEFAULTTONULL);
        if mon.0.is_null()
            || !GetMonitorInfoW(mon, &mut m.monitorInfo).as_bool()
            || !window::contains(&m.monitorInfo.rcMonitor, client)
        {
            return None;
        }
        let (mut np, mut nm) = (0, 0);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm).0 != 0
            || np > 512
            || nm > 4096
        {
            return None;
        }
        let DisplayBuffers { paths, modes } = buffers;
        paths.resize(np as usize, DISPLAYCONFIG_PATH_INFO::default());
        modes.resize(nm as usize, DISPLAYCONFIG_MODE_INFO::default());
        if QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut np,
            paths.as_mut_ptr(),
            &mut nm,
            modes.as_mut_ptr(),
            None,
        )
        .0 != 0
        {
            return None;
        }
        let path = unique_path(paths.get(..np as usize)?, &m.szDevice, |path| {
            let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
            source.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                size: size_of_val(&source) as u32,
                adapterId: path.sourceInfo.adapterId,
                id: path.sourceInfo.id,
            };
            (DisplayConfigGetDeviceInfo(&mut source.header) == 0)
                .then_some(source.viewGdiDeviceName)
        })?;
        let target = |r#type, size| DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type,
            size,
            adapterId: path.targetInfo.adapterId,
            id: path.targetInfo.id,
        };
        let mut info = AdvancedInfo2 {
            header: target(
                DISPLAYCONFIG_DEVICE_INFO_TYPE(15),
                size_of::<AdvancedInfo2>() as u32,
            ),
            ..Default::default()
        };
        let (mode, bits) = if DisplayConfigGetDeviceInfo(&mut info.header) == 0 {
            (output_mode(info.flags, info.mode), info.bits)
        } else {
            let mut legacy = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO::default();
            legacy.header = target(
                DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
                size_of_val(&legacy) as u32,
            );
            if DisplayConfigGetDeviceInfo(&mut legacy.header) != 0 {
                return None;
            }
            (
                output_mode(legacy.Anonymous.value, 0),
                legacy.bitsPerColorChannel,
            )
        };
        let mut level = DISPLAYCONFIG_SDR_WHITE_LEVEL::default();
        level.header = target(
            DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
            size_of_val(&level) as u32,
        );
        let valid = DisplayConfigGetDeviceInfo(&mut level.header) == 0
            && (1000..=12500).contains(&level.SDRWhiteLevel);
        Some(Display {
            adapter: ((path.targetInfo.adapterId.HighPart as u64) << 32)
                | path.targetInfo.adapterId.LowPart as u64,
            target: path.targetInfo.id,
            mode,
            bits_per_channel: Some(bits),
            white_level: valid.then_some(level.SDRWhiteLevel),
        })
    }
}

#[derive(Default)]
pub(super) struct Reader {
    key: Option<WindowKey>,
    buffers: DisplayBuffers,
    generation: u64,
    wgc: Option<Wgc>,
    paint: Option<Paint>,
    fallback: Option<String>,
}

impl Reader {
    fn change(&mut self, key: Option<WindowKey>) -> bool {
        if self.key == key {
            return false;
        }
        self.key = key;
        self.generation += 1;
        self.paint = None;
        self.wgc = None;
        self.fallback = None;
        true
    }

    fn verify(&mut self, before: Snapshot, after: Snapshot) -> io::Result<()> {
        if before != after {
            self.change(None);
            return Err(io::Error::other(
                "Window geometry or display changed during capture",
            ));
        }
        Ok(())
    }

    fn configure(&mut self, key: WindowKey, open: impl FnOnce() -> io::Result<Wgc>) -> Duration {
        // An unchanged setup failure does not allocate a new device per
        // preview. A window or output transition opens a new generation.
        if !self.change(Some(key)) {
            return Duration::ZERO;
        }
        let begin = Instant::now();
        match key.check().and_then(|_| open()) {
            Ok(wgc) => self.wgc = Some(wgc),
            Err(e) => self.fallback = Some(e.to_string()),
        }
        begin.elapsed()
    }

    pub(super) fn read(
        &mut self,
        raw: *mut std::ffi::c_void,
        w: i32,
        h: i32,
        bounds: Bounds,
    ) -> io::Result<(RgbImage, Value)> {
        let hwnd = HWND(raw);
        let before = Snapshot::read(hwnd, w, h, &mut self.buffers);
        let key = before.key;
        let screen = key.screen;
        let setup = self.configure(key, || Wgc::new(hwnd, w, h));
        if let Some(wgc) = &mut self.wgc {
            match wgc.read(key, bounds) {
                Ok((pixels, mut color)) => {
                    let after = Snapshot::read(hwnd, w, h, &mut self.buffers);
                    self.verify(before, after)?;
                    color["surface_generation"] = json!(self.generation);
                    color["setup_us"] = json!(setup.as_micros());
                    color["auto_hdr"] = json!("unknown");
                    color["layers"] = json!("composited client without cursor");
                    return Ok((pixels, color));
                }
                Err(e) => {
                    // A running pool was lost. Re-negotiate on the next
                    // request even if the HWND and its size are unchanged.
                    self.change(None);
                    self.fallback = Some(e.to_string());
                }
            }
        }
        let start = Instant::now();
        let dc = match &mut self.paint {
            Some(dc) => dc,
            None => self.paint.insert(Paint::new(w, h)?),
        };
        let pixels = dc.read(raw)?;
        let readback = start.elapsed();
        let convert = Instant::now();
        let image = resize::bgrx(pixels, w as u32, h as u32, w as usize * 4, false, bounds)?;
        let conversion = convert.elapsed();
        let after = Snapshot::read(hwnd, w, h, &mut self.buffers);
        self.verify(before, after)?;
        Ok((
            image,
            json!({
                "source":"PrintWindow BGRX8","surface_generation":self.generation,"display":screen,
                "input":"full-range sRGB assumed","alpha":"ignored","orientation":"bottom-up",
                "layers":"painted client","curve":"pass-through","output":"sRGB assumed",
                "fallback":self.fallback,"clipping_possible":true,"auto_hdr":"unknown",
                "warning":"Limited preview. Source range and presentation freshness are unverified.",
                "setup_us":setup.as_micros(),
                "readback_us":readback.as_micros(),"conversion_us":conversion.as_micros()
            }),
        ))
    }
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() }
    }
}
struct Pool(Direct3D11CaptureFramePool);
impl Drop for Pool {
    fn drop(&mut self) {
        let _ = self.0.Close();
    }
}
struct Session(windows::Graphics::Capture::GraphicsCaptureSession);
impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.0.Close();
    }
}

struct Wgc {
    _session: Session,
    pool: Pool,
    events: std::sync::mpsc::Receiver<()>,
    ctx: ID3D11DeviceContext,
    dest: ID3D11Texture2D,
    size: windows::Graphics::SizeInt32,
    _apartment: Apartment,
}

impl Wgc {
    fn new(hwnd: HWND, w: i32, h: i32) -> io::Result<Self> {
        // The capture provider can still be dispatching callbacks after Close.
        // Keep one process-wide MTA reference so that exiting the last readback
        // thread cannot unload the provider under its pending callbacks.
        static MTA: std::sync::OnceLock<windows::core::Result<()>> = std::sync::OnceLock::new();
        MTA.get_or_init(|| unsafe {
            windows::Win32::System::Com::CoIncrementMTAUsage().map(|_| ())
        })
        .clone()?;
        // The capture worker owns this apartment, D3D device and frame pool.
        // End the session before closing the pool and releasing WinRT.
        unsafe {
            RoInitialize(RO_INIT_MULTITHREADED)?;
            let _apartment = Apartment;
            let item: GraphicsCaptureItem =
                factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?
                    .CreateForWindow(hwnd)?;
            let mut size = item.Size()?;
            // On a private desktop there may be no initial DWM extent. Only
            // accept a frame if the actual ContentSize verifies this client.
            if (size.Width, size.Height) == (0, 0) {
                size.Width = w;
                size.Height = h;
            }
            if !(w..=9216).contains(&size.Width) || !(h..=9216).contains(&size.Height) {
                return Err(io::Error::other(format!(
                    "Invalid capture item {}x{} for {w}x{h}",
                    size.Width, size.Height
                )));
            }
            let (mut device, mut context) = (None, None);
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
            let dev = device.ok_or_else(|| io::Error::other("No capture device"))?;
            let ctx = context.ok_or_else(|| io::Error::other("No capture context"))?;
            let rt: IDirect3DDevice =
                CreateDirect3D11DeviceFromDXGIDevice(&dev.cast::<IDXGIDevice>()?)?.cast()?;
            let pool = Pool(Direct3D11CaptureFramePool::CreateFreeThreaded(
                &rt,
                DirectXPixelFormat::R16G16B16A16Float,
                2,
                size,
            )?);
            let (tx, events) = std::sync::mpsc::sync_channel(1);
            let arrived = windows::Foundation::TypedEventHandler::<
                Direct3D11CaptureFramePool,
                windows::core::IInspectable,
            >::new(move |_, _| {
                let _ = tx.try_send(());
                Ok(())
            });
            pool.0.FrameArrived(&arrived)?;
            let staging = D3D11_TEXTURE2D_DESC {
                Width: w as u32,
                Height: h as u32,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                ..Default::default()
            };
            let mut dest = None;
            dev.CreateTexture2D(&staging, None, Some(&mut dest))?;
            let dest = dest.ok_or_else(|| io::Error::other("No staging texture"))?;
            let session = Session(pool.0.CreateCaptureSession(&item)?);
            session.0.SetIsCursorCaptureEnabled(false)?;
            session.0.StartCapture()?;
            Ok(Self {
                _session: session,
                pool,
                events,
                ctx,
                dest,
                size,
                _apartment,
            })
        }
    }

    fn read(&self, key: WindowKey, bounds: Bounds) -> io::Result<(RgbImage, Value)> {
        let WindowKey { w, h, screen, .. } = key;
        let size = self.size;
        let ctx = &self.ctx;
        let dest = &self.dest;
        let start = Instant::now();
        let until = start + Duration::from_millis(700);
        // Release pending buffers. Only a notification for a frame with a QPC
        // timestamp after this request can satisfy the next acquisition.
        let after = counter_time()?;
        let (frame, stamp) = loop {
            if Instant::now() >= until {
                return Err(io::Error::other("No fresh FP16 frame within 700ms"));
            }
            if let Ok(frame) = self.pool.0.TryGetNextFrame() {
                let stamp = frame.SystemRelativeTime()?.Duration;
                if stamp > after {
                    break (frame, stamp);
                }
                frame.Close()?;
            } else {
                self.events
                    .recv_timeout(until.saturating_duration_since(Instant::now()))
                    .map_err(|_| io::Error::other("No FP16 window frame within 700ms"))?;
            }
        };
        unsafe {
            let actual = frame.ContentSize()?;
            if actual.Width != size.Width || actual.Height != size.Height {
                return Err(io::Error::other("Window resized during FP16 capture"));
            }
            let (left, top) = key.crop(actual.Width, actual.Height)?;
            let texture: ID3D11Texture2D = frame
                .Surface()?
                .cast::<IDirect3DDxgiInterfaceAccess>()?
                .GetInterface()?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);
            if desc.Format != DXGI_FORMAT_R16G16B16A16_FLOAT
                || desc.Width < size.Width as u32
                || desc.Height < size.Height as u32
                || desc.SampleDesc.Count != 1
            {
                return Err(io::Error::other("Unexpected FP16 surface"));
            }
            let region = D3D11_BOX {
                left: left as u32,
                top: top as u32,
                front: 0,
                right: (left + w) as u32,
                bottom: (top + h) as u32,
                back: 1,
            };
            ctx.CopySubresourceRegion(dest, 0, 0, 0, 0, &texture, 0, Some(&region));
            ctx.Flush();
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            let until = Instant::now() + Duration::from_millis(350);
            loop {
                match ctx.Map(
                    dest,
                    0,
                    D3D11_MAP_READ,
                    D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
                    Some(&mut mapped),
                ) {
                    Ok(()) => break,
                    Err(e)
                        if e.code() == DXGI_ERROR_WAS_STILL_DRAWING && Instant::now() < until =>
                    {
                        thread::sleep(Duration::from_millis(2))
                    }
                    Err(e) => return Err(io::Error::other(e)),
                }
            }
            let pitch = mapped.RowPitch as usize;
            let readback = start.elapsed();
            let timer = Instant::now();
            let result =
                if mapped.pData.is_null() || pitch < (w as usize) * 8 || pitch > 1024 * 1024 {
                    Err(io::Error::other("Invalid FP16 pitch"))
                } else {
                    // Address only initialized pixels, excluding staging padding.
                    let row = |y: usize| {
                        std::slice::from_raw_parts(
                            mapped.pData.cast::<u8>().add(y * pitch),
                            w as usize * 8,
                        )
                    };
                    convert(w as u32, h as u32, row, screen, bounds)
                };
            ctx.Unmap(dest, 0);
            frame.Close()?;
            let (image, mut color) = result?;
            color["readback_us"] = json!(readback.as_micros());
            color["conversion_us"] = json!(timer.elapsed().as_micros());
            color["source_qpc_100ns"] = json!(stamp);
            color["row_pitch"] = json!(pitch);
            Ok((image, color))
        }
    }
}

fn linear(bits: u16) -> f32 {
    let unsigned = bits & 0x7fff;
    let value = match unsigned >> 10 {
        0 => f32::from(unsigned) / 16777216.0,
        1..=30 => f32::from_bits((u32::from(unsigned) << 13) + (112 << 23)),
        _ => f32::NAN,
    };
    if bits & 0x8000 == 0 { value } else { -value }
}

pub(super) fn srgb(x: f32) -> u8 {
    let y = if x <= 0.0031308 {
        12.92 * x
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    };
    (y * 255.0 + 0.5) as u8
}
pub(super) fn gain(m: f32) -> f32 {
    if m <= KNEE {
        1.0
    } else {
        (KNEE + HEADROOM * (m - KNEE) / (m - KNEE + HEADROOM)) / m
    }
}
fn white(screen: Display) -> io::Result<f32> {
    match screen.mode {
        Some(Mode::Sdr | Mode::Wcg) => Ok(1.),
        Some(Mode::Hdr) => screen
            .white_level
            .filter(|n| (1000..=12500).contains(n))
            .map(|n| n as f32 / 1000.)
            .ok_or_else(|| io::Error::other("Unknown SDR white on HDR target")),
        None => Err(io::Error::other(
            "No verified single display and Windows color mode for the full client",
        )),
    }
}

/// Compress extended linear BT.709 around the equal-luminance neutral.
/// SDR white and in-gamut SDR UI pass through with no shoulder.
#[inline(always)]
pub(super) fn encode_linear(rgb: [f32; 3], hdr: bool) -> [u8; 3] {
    let [r, g, b] = LUMA_709;
    let y = r * rgb[0] + g * rgb[1] + b * rgb[2];
    if y <= 0.0 {
        return [0; 3];
    }
    let mut factor = 1f32;
    let low = rgb[0].min(rgb[1]).min(rgb[2]);
    if low < 0. {
        factor = y / (y - low);
    }
    let high = rgb[0].max(rgb[1]).max(rgb[2]);
    if !hdr && high > 1. {
        if y >= 1. {
            return [255; 3];
        }
        factor = factor.min((1. - y) / (high - y));
    }
    let scale = if hdr {
        gain(y + (high - y) * factor)
    } else {
        1.
    };
    rgb.map(|v| resize::encode_unit((y + (v - y) * factor) * scale))
}

pub(super) const LUMA_709: [f32; 3] = [0.2126, 0.7152, 0.0722];
pub(super) const KNEE: f32 = 0.65;
pub(super) const HEADROOM: f32 = 0.35;

fn convert<'a>(
    w: u32,
    h: u32,
    row: impl Fn(usize) -> &'a [u8],
    screen: Display,
    bounds: Bounds,
) -> io::Result<(RgbImage, Value)> {
    let white = white(screen)?;
    let hdr = screen.mode == Some(Mode::Hdr);
    let (ow, oh) = bounds.fit(w, h);
    let mut image = RgbImage::new(ow, oh);
    let mut invalid = false;
    let mut highlights = 0u64;
    let mut peak = 0f32;
    let mut extended = false;
    let mut seen = vec![0; w as usize];
    resize::filter(
        &mut image,
        w,
        h,
        |x, y| {
            let bytes = &row(y as usize)[x as usize * 8..][..8];
            let [r, g, b, a] = std::array::from_fn(|i| {
                linear(u16::from_le_bytes([bytes[2 * i], bytes[2 * i + 1]]))
            });
            if ![r, g, b].iter().all(|v| v.is_finite()) || !(0.0..=1.0).contains(&a) {
                invalid = true;
                return [0.; 3];
            }
            // WGC exposes premultiplied linear samples. Composite once over
            // black. Empty alpha has no associated visible color.
            if a == 0.0 {
                return [0.; 3];
            }
            let maximum = r.max(g).max(b);
            peak = peak.max(maximum);
            extended |= r.min(g).min(b) < 0. || maximum > white;
            if maximum > white * 1.001 && seen[x as usize] <= y {
                // Fractional footprints may revisit a source pixel. Each
                // source column visits new rows in increasing order.
                seen[x as usize] = y + 1;
                highlights += 1;
            }
            [r / white, g / white, b / white]
        },
        |rgb| encode_linear(rgb, hdr),
    );
    if invalid {
        return Err(io::Error::other("Invalid FP16 color or alpha sample"));
    }
    Ok((
        image,
        json!({
            "source":"Windows.Graphics.Capture RGBA16F","input":"linear scRGB",
            "orientation":"top-down","alpha":"premultiplied over black","display":screen,
            "reference": if hdr { "Windows SDR white level" } else { "display-relative SDR white" },
            "sdr_white_nits":hdr.then_some(white * 80.),
            "scrgb_white":white,"peak_channel_scrgb":peak,"above_white":highlights,
            "warning":(hdr||extended).then_some("Extended gamut or HDR range mapped to SDR"),
            "output":"sRGB","curve":if hdr{"shoulder-0.65"}else{"identity"}
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mirrored_source_has_no_unique_target_white_even_after_reordering() {
        let path = |source, target| {
            let mut item = DISPLAYCONFIG_PATH_INFO::default();
            item.sourceInfo.id = source;
            item.targetInfo.id = target;
            item
        };
        let a = path(1, 6);
        let b = path(2, 7);
        let clone = path(2, 9);
        let name = |p: &DISPLAYCONFIG_PATH_INFO| Some([p.sourceInfo.id as u16; 32]);
        for pair in [[a, b], [b, a]] {
            assert_eq!(unique_path(&pair, &[2; 32], name).unwrap().targetInfo.id, 7);
            assert!(unique_path(&pair, &[3; 32], name).is_none());
            assert!(
                unique_path(&pair, &[2; 32], |p| if p.sourceInfo.id == 1 {
                    None
                } else {
                    name(p)
                })
                .is_none()
            );
        }
        for triple in [[a, b, clone], [clone, b, a], [b, a, clone]] {
            assert!(unique_path(&triple, &[2; 32], name).is_none());
            assert_eq!(
                unique_path(&triple, &[1; 32], name).unwrap().targetInfo.id,
                6
            );
        }
    }

    #[test]
    fn a_series_cannot_carry_over_a_white_level_or_target_during_migration() -> io::Result<()> {
        let row = [0x3c00u16; 4].map(u16::to_le_bytes).concat();
        let read = |screen| convert(1, 1, |_| &row, screen, Bounds::default()).map(|v| v.1);
        let monitor = Display {
            adapter: 4,
            target: 1,
            mode: Some(Mode::Hdr),
            white_level: Some(2000),
            bits_per_channel: Some(10),
        };
        let baseline = read(monitor)?;
        super::super::continuous(&baseline, &read(monitor)?)?;
        for changed in [
            Display {
                target: 2,
                ..monitor
            },
            Display {
                adapter: 9,
                ..monitor
            },
            Display {
                white_level: Some(2100),
                ..monitor
            },
            Display {
                mode: Some(Mode::Wcg),
                ..monitor
            },
            Display {
                mode: Some(Mode::Sdr),
                ..monitor
            },
        ] {
            assert!(super::super::continuous(&baseline, &read(changed)?).is_err());
        }
        Ok(())
    }

    #[test]
    fn fp16_white_levels_and_output_modes_are_independent_of_channel_depth() {
        // All three devices report 10 bits. Different SDR reference levels
        // encode the same relative luminance in the three HDR samples.
        for (white, half) in [(1000, 0x3800u16), (2000, 0x3c00), (3000, 0x3e00)] {
            let screen = Display {
                target: 7,
                adapter: 4,
                mode: output_mode(3, 2),
                bits_per_channel: Some(10),
                white_level: Some(white),
            };
            let data = [half, half, half, 0x3c00].map(u16::to_le_bytes).concat();
            let (image, info) = convert(1, 1, |_| &data, screen, Bounds::default()).unwrap();
            assert_eq!(image.as_raw(), &[188; 3]);
            assert_eq!(info["display"]["mode"], "HDR");
            assert_eq!(
                info["sdr_white_nits"].as_f64(),
                Some(f64::from(white) * 0.08)
            );
            assert_eq!(info["above_white"], 0);
            assert!(info["warning"].is_string());
            for invalid in [None, Some(999), Some(12501)] {
                assert!(
                    convert(
                        1,
                        1,
                        |_| &data,
                        Display {
                            white_level: invalid,
                            ..screen
                        },
                        Bounds::default()
                    )
                    .is_err()
                );
            }
        }
        let row = [0x3800u16, 0x3800, 0x3800, 0x3c00]
            .map(u16::to_le_bytes)
            .concat();
        for (flags, mode, name) in [(1, 0, "SDR"), (3, 1, "WCG")] {
            let (image, info) = convert(
                1,
                1,
                |_| &row,
                Display {
                    mode: output_mode(flags, mode),
                    white_level: Some(3000),
                    bits_per_channel: Some(10),
                    ..Default::default()
                },
                Bounds::default(),
            )
            .unwrap();
            assert_eq!(image.as_raw(), &[188; 3]);
            assert_eq!(info["display"]["mode"], name);
            assert!(info["sdr_white_nits"].is_null());
            assert_eq!(info["reference"], "display-relative SDR white");
            assert_eq!(info["scrgb_white"], 1.);
            assert!(info["warning"].is_null());
        }
    }

    #[test]
    fn fractional_footprints_count_each_highlight_once_and_reject_invalid_alpha() {
        let display = Display {
            mode: Some(Mode::Hdr),
            white_level: Some(1000),
            ..Default::default()
        };
        let row = [0x4000u16, 0x3800, 0, 0x3c00]
            .map(u16::to_le_bytes)
            .concat()
            .repeat(5);
        let bounds = Bounds::from(&super::super::Options {
            width: Some(3),
            ..Default::default()
        });
        let (image, info) = convert(5, 5, |_| &row, display, bounds).unwrap();
        assert_eq!(image.dimensions(), (3, 3));
        assert_eq!(info["above_white"], 25);
        for bad in [0x7e00u16, 0xfc00, 0x7c00, 0x3c01, 0xb800] {
            let mut data = row.clone();
            data[38..40].copy_from_slice(&bad.to_le_bytes());
            assert!(convert(5, 5, |_| &data, display, bounds).is_err());
        }
    }
    #[test]
    fn half_and_reference_white() {
        assert_eq!(linear(0x3c00), 1.);
        assert_eq!(linear(0x8001), -2f32.powi(-24));
        assert_eq!(linear(0x0001), 2f32.powi(-24));
        assert_eq!(linear(0x7bff), 65504.);
        for bad in [0x7c00, 0xfc00, 0x7fff] {
            assert!(linear(bad).is_nan())
        }
        let row = [0x3e00u16, 0, 0, 0x3c00, 0x4600, 0x4600, 0x4600, 0x3c00]
            .map(u16::to_le_bytes)
            .concat();
        let (image, meta) = convert(
            2,
            1,
            |_| &row,
            Display {
                mode: Some(Mode::Hdr),
                white_level: Some(3000),
                bits_per_channel: Some(10),
                ..Default::default()
            },
            Bounds::default(),
        )
        .unwrap();
        assert_eq!(meta["above_white"], 1);
        assert_eq!(image.as_raw()[0], 188);
        assert!(image.as_raw()[3] > 220 && image.as_raw()[3] < 255);
        assert_eq!(image.as_raw()[3], image.as_raw()[5]);
    }

    #[test]
    fn display_mode_and_signed_light_precede_quantization() {
        assert!(white(Display::default()).is_err());
        assert!(
            white(Display {
                mode: Some(Mode::Hdr),
                ..Default::default()
            })
            .is_err()
        );
        assert!(output_mode(2, 0).is_none());
        assert!(output_mode(0, 2).is_none());
        let data = [0xb800u16, 0x3c00, 0, 0x3c00, 0x3c00, 0, 0, 0x3c00, 0xbeef]
            .map(u16::to_le_bytes)
            .concat();
        for mode in [output_mode(0, 0), output_mode(2, 1)] {
            let screen = Display {
                mode,
                white_level: Some(3000),
                ..Default::default()
            };
            let bounds = Bounds::from(&super::super::Options {
                width: Some(1),
                ..Default::default()
            });
            let (image, meta) = convert(2, 1, |_| &data, screen, bounds).unwrap();
            assert_eq!(image.get_pixel(0, 0).0, [137, 188, 0]);
            assert_eq!(meta["curve"], "identity");
            assert_eq!(encode_linear([1.; 3], false), [255; 3]);
            let alpha = [0x3800u16, 0, 0, 0x3800, 0x3c00, 0, 0, 0]
                .map(u16::to_le_bytes)
                .concat();
            let (image, _) = convert(2, 1, |_| &alpha, screen, bounds).unwrap();
            assert_eq!(image.get_pixel(0, 0).0, [137, 0, 0]);
            for i in 0..4 {
                let mut bad = data.clone();
                bad[2 * i..2 * i + 2].copy_from_slice(&0x7c00u16.to_le_bytes());
                assert!(convert(2, 1, |_| &bad, screen, bounds).is_err());
            }
        }
    }
}
