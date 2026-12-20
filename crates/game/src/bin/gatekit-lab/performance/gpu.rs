//! Process-specific DXCore state only. An engine's cumulative running
//! time over a sampling interval cannot identify work for one present.
use super::*;
use serde::Serialize;
use std::ffi::c_void;
use windows::{
    Win32::Graphics::DXCore::*,
    core::{HRESULT, Interface},
};

// windows 0.62 has IDXCoreAdapter. Its SDK 26100 extension supplies
// the physical adapter index for engine counts and names.
#[repr(transparent)]
#[derive(Clone)]
struct Adapter1(IDXCoreAdapter);
unsafe impl Interface for Adapter1 {
    type Vtable = Adapter1Vtbl;
    const IID: windows::core::GUID =
        windows::core::GUID::from_u128(0xa0783366_cfa3_43be_9d79_55b2da97c63c);
}
#[repr(C)]
struct Adapter1Vtbl {
    base: IDXCoreAdapter_Vtbl,
    get_property_with_input: unsafe extern "system" fn(
        *mut c_void,
        DXCoreAdapterProperty,
        usize,
        *const c_void,
        usize,
        *mut c_void,
    ) -> HRESULT,
}
const PHYSICAL_COUNT: DXCoreAdapterProperty = DXCoreAdapterProperty(15);
const ENGINE_COUNT: DXCoreAdapterProperty = DXCoreAdapterProperty(16);
const ENGINE_NAME: DXCoreAdapterProperty = DXCoreAdapterProperty(17);
const PROCESS_MEMORY: DXCoreAdapterState = DXCoreAdapterState(3);
const PROCESS_ENGINE: DXCoreAdapterState = DXCoreAdapterState(5);

#[repr(C)]
struct EngineName {
    physical: u32,
    engine: u32,
    length: u32,
    text: *mut u16,
}

#[repr(C)]
#[derive(Default)]
struct Time {
    us: u64,
    valid: u8,
}
#[repr(C)]
#[derive(Default)]
struct Allocation {
    usage: Usage,
    valid: u8,
}
#[repr(C)]
#[derive(Debug, Default, Serialize, serde::Deserialize, Clone, Copy)]
pub(super) struct Usage {
    pub committed: u64,
    pub resident: u64,
}

#[derive(Serialize)]
pub(super) struct Adapter {
    #[serde(skip)]
    api: IDXCoreAdapter,
    luid: String,
    description: Option<String>,
    driver: Option<String>,
    physical: u32,
    memory_supported: bool,
    engines_supported: bool,
    engines: Vec<Option<String>>,
}
#[derive(Debug, Serialize, serde::Deserialize)]
pub(super) struct Sample {
    pub dedicated_bytes: Option<Usage>,
    pub shared_bytes: Option<Usage>,
    pub engine_total_us: Vec<Option<u64>>,
}

pub(super) fn summary<'a>(data: impl Iterator<Item = &'a Sample>) -> Value {
    let samples: Vec<_> = data.collect();
    let memory = |field: fn(&Sample) -> Option<Usage>| {
        let points: Vec<_> = samples.iter().filter_map(|s| field(s)).collect();
        json!({"available":points.len(),"samples":samples.len(),
            "peak_committed_bytes":points.iter().map(|u|u.committed).max(),
            "peak_reported_resident_bytes":points.iter().map(|u|u.resident).max()})
    };
    let engines:Vec<_>=(0..samples.first().map_or(0,|s|s.engine_total_us.len())).map(|index|{
        let total=samples.len().saturating_sub(1);
        let mut resets=0usize;
        let intervals:Vec<_>=samples.windows(2).filter_map(|pair|{
            let a=pair[0].engine_total_us[index]?;
            let b=pair[1].engine_total_us[index]?;
            if b<a{resets+=1;}
            b.checked_sub(a)
        }).collect();
        json!({"index":index,"intervals":total,"usable":intervals.len(),"counter_resets":resets,
            "comparable_fraction":(total!=0).then(||intervals.len() as f64/total as f64),
            "observed_running_us":(!intervals.is_empty()).then(||intervals.into_iter().sum::<u64>())})
    }).collect();
    json!({"dedicated":memory(|s|s.dedicated_bytes),"shared":memory(|s|s.shared_bytes),"engines":engines})
}

#[test]
fn gaps_and_resets_do_not_count_as_work() {
    let data = [Some(10), Some(17), None, Some(100), Some(3), Some(8)].map(|time| Sample {
        dedicated_bytes: None,
        shared_bytes: Some(Usage::default()),
        engine_total_us: vec![time, None],
    });
    let report = summary(data.iter());
    let e = &report["engines"][0];
    assert_eq!(e["observed_running_us"], 12);
    assert_eq!(e["counter_resets"], 1);
    assert_eq!(e["comparable_fraction"], 0.4);
    assert!(report["engines"][1]["observed_running_us"].is_null());
    assert!(report["dedicated"]["peak_committed_bytes"].is_null());
    assert_eq!(report["shared"]["peak_committed_bytes"], 0);
}

fn property<T: Default>(a: &IDXCoreAdapter, p: DXCoreAdapterProperty) -> Option<T> {
    let mut value = T::default();
    unsafe {
        if !a.IsPropertySupported(p) || a.GetPropertySize(p).ok()? != size_of::<T>() {
            return None;
        }
        a.GetProperty(p, size_of::<T>(), (&raw mut value).cast())
            .ok()?;
    }
    Some(value)
}

fn name(a: &IDXCoreAdapter) -> Option<String> {
    unsafe {
        let bytes = a.GetPropertySize(DriverDescription).ok()?;
        if !(1..=4096).contains(&bytes) {
            return None;
        }
        let mut buf = vec![0u8; bytes];
        a.GetProperty(DriverDescription, bytes, buf.as_mut_ptr().cast())
            .ok()?;
        Some(
            String::from_utf8_lossy(&buf)
                .trim_end_matches('\0')
                .to_owned(),
        )
    }
}

fn indexed<T>(a: &Adapter1, p: DXCoreAdapterProperty, data: &T) -> Option<u32> {
    let mut value = 0u32;
    unsafe {
        (a.vtable().get_property_with_input)(
            a.as_raw(),
            p,
            size_of::<T>(),
            std::ptr::from_ref(data).cast(),
            size_of::<u32>(),
            (&raw mut value).cast(),
        )
        .ok()
        .ok()?;
    }
    Some(value)
}

fn engine_names(a: &IDXCoreAdapter, physical: u32) -> Option<Vec<Option<String>>> {
    let adapter = a.cast::<Adapter1>().ok()?;
    let count = indexed(&adapter, ENGINE_COUNT, &physical)?;
    if !(1..=256).contains(&count) {
        return None;
    }
    Some(
        (0..count)
            .map(|engine| {
                let mut text = [0u16; 256];
                let input = EngineName {
                    physical,
                    engine,
                    length: text.len() as u32,
                    text: text.as_mut_ptr(),
                };
                indexed(&adapter, ENGINE_NAME, &input)?;
                let len = text.iter().position(|&c| c == 0)?;
                (len != 0).then(|| String::from_utf16_lossy(&text[..len]))
            })
            .collect(),
    )
}

pub(super) fn adapters() -> Result<Vec<Adapter>> {
    let factory: IDXCoreAdapterFactory = unsafe { DXCoreCreateAdapterFactory()? };
    let list: IDXCoreAdapterList =
        unsafe { factory.CreateAdapterList(&[DXCORE_ADAPTER_ATTRIBUTE_D3D11_GRAPHICS])? };
    let mut found = Vec::new();
    for index in 0..unsafe { list.GetAdapterCount() } {
        let api: IDXCoreAdapter = unsafe { list.GetAdapter(index)? };
        if property::<u8>(&api, IsHardware) != Some(1) {
            continue;
        }
        let luid = property::<u64>(&api, InstanceLuid).ok_or("DXCore missing LUID")?;
        let count = property::<u32>(&api, PHYSICAL_COUNT).unwrap_or(1);
        if !(1..=32).contains(&count) {
            return Err("Invalid DXCore physical count".into());
        }
        for physical in 0..count {
            let engines = engine_names(&api, physical).unwrap_or_default();
            found.push(Adapter {
                api: api.clone(),
                luid: format!("{luid:016x}"),
                description: name(&api),
                driver: property::<u64>(&api, DriverVersion).map(|v| {
                    format!(
                        "{}.{}.{}.{}",
                        v >> 48,
                        v >> 32 & 65535,
                        v >> 16 & 65535,
                        v & 65535
                    )
                }),
                physical,
                memory_supported: unsafe { api.IsQueryStateSupported(PROCESS_MEMORY) },
                engines_supported: !engines.is_empty()
                    && unsafe { api.IsQueryStateSupported(PROCESS_ENGINE) },
                engines,
            });
        }
    }
    if unsafe { list.IsStale() } || found.is_empty() {
        return Err("No current DXCore graphics adapter".into());
    }
    Ok(found)
}

impl Adapter {
    fn query<T: Default>(&self, which: DXCoreAdapterState, group: u32, pid: u32) -> Option<T> {
        let input = [self.physical, group, pid];
        let mut value = T::default();
        unsafe {
            self.api
                .QueryState(
                    which,
                    size_of_val(&input),
                    Some(input.as_ptr().cast()),
                    size_of::<T>(),
                    (&raw mut value).cast(),
                )
                .ok()?;
        }
        Some(value)
    }

    pub(super) fn sample(&self, pid: u32) -> Sample {
        let valid = unsafe { self.api.IsValid() };
        let memory = |group| {
            if !valid || !self.memory_supported {
                return None;
            }
            let value: Allocation = self.query(PROCESS_MEMORY, group, pid)?;
            (value.valid == 1).then_some(value.usage)
        };
        let engine_total_us = (0..self.engines.len())
            .map(|i| {
                if !valid || !self.engines_supported {
                    return None;
                }
                let value: Time = self.query(PROCESS_ENGINE, i as u32, pid)?;
                (value.valid == 1).then_some(value.us)
            })
            .collect();
        Sample {
            dedicated_bytes: memory(0),
            shared_bytes: memory(1),
            engine_total_us,
        }
    }
}

#[test]
#[ignore = "requires a physical D3D11 adapter and process-specific DXCore counters"]
fn offscreen_process() -> Result<()> {
    use windows::Win32::{
        Foundation::HMODULE,
        Graphics::{Direct3D::*, Direct3D11::*, Dxgi::Common::*},
    };
    let mut device = None;
    let mut context = None;
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_FLAG(0),
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )?;
    }
    let adapters = adapters()?;
    let sample = || {
        adapters
            .iter()
            .map(|a| a.sample(std::process::id()))
            .collect::<Vec<_>>()
    };
    let started = Instant::now();
    let before = sample();
    let device = device.unwrap();
    let context = context.unwrap();
    let desc = D3D11_TEXTURE2D_DESC {
        Width: 2048,
        Height: 2048,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
        ..Default::default()
    };
    let mut target = None;
    let mut view = None;
    let mut stage = None;
    unsafe {
        device.CreateTexture2D(&desc, None, Some(&mut target))?;
        let target = target.unwrap();
        device.CreateRenderTargetView(&target, None, Some(&mut view))?;
        let view = view.unwrap();
        let desc = D3D11_TEXTURE2D_DESC {
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            ..desc
        };
        device.CreateTexture2D(&desc, None, Some(&mut stage))?;
        let stage = stage.as_ref().unwrap();
        let query = |kind| {
            let mut q = None;
            device.CreateQuery(
                &D3D11_QUERY_DESC {
                    Query: kind,
                    MiscFlags: 0,
                },
                Some(&mut q),
            )?;
            Ok::<_, windows::core::Error>(q.unwrap())
        };
        let disjoint = query(D3D11_QUERY_TIMESTAMP_DISJOINT)?;
        let first = query(D3D11_QUERY_TIMESTAMP)?;
        let last = query(D3D11_QUERY_TIMESTAMP)?;
        context.Begin(&disjoint);
        context.End(&first);
        for n in 0..32 {
            context.ClearRenderTargetView(&view, &[1., n as f32 / 32., 0., 1.]);
            context.CopyResource(stage, &target);
        }
        context.End(&last);
        context.End(&disjoint);
        context.CopyResource(stage, &target);
        // Only this standalone fixture waits for its own work to finish.
        let mut map = D3D11_MAPPED_SUBRESOURCE::default();
        context.Map(stage, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
        let red = map.pData.cast::<u8>().read();
        context.Unmap(stage, 0);
        assert_eq!(red, 255);
        let mut timings = D3D11_QUERY_DATA_TIMESTAMP_DISJOINT::default();
        let mut begin = 0u64;
        let mut end = 0u64;
        // The staging barrier follows both markers. Reject unavailable data.
        for (q, out, len) in [
            (
                disjoint,
                (&raw mut timings).cast::<c_void>(),
                size_of_val(&timings),
            ),
            (first, (&raw mut begin).cast(), 8),
            (last, (&raw mut end).cast(), 8),
        ] {
            let hr = (context.vtable().GetData)(
                context.as_raw(),
                q.as_raw(),
                out,
                len as u32,
                D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32,
            );
            assert_eq!(hr.0, 0);
        }
        assert!(!timings.Disjoint.as_bool() && timings.Frequency > 0 && end > begin);
        eprintln!(
            "Offscreen marker interval {} us",
            (end - begin) as f64 * 1e6 / timings.Frequency as f64
        );
    }
    let after = sample();
    eprintln!("Enclosing elapsed {} us", started.elapsed().as_micros());
    eprintln!(
        "{}",
        json!({"adapters":adapters,"before":before,"after":after})
    );
    assert!(before.iter().zip(&after).any(|(a, b)| {
        b.dedicated_bytes.is_some()
            && a.engine_total_us
                .iter()
                .zip(&b.engine_total_us)
                .any(|(first, last)| matches!((first,last),(Some(x),Some(y)) if y>x))
    }));
    Ok(())
}
