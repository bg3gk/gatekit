use super::*;
use std::{
    ffi::{OsString, c_void},
    os::windows::ffi::OsStringExt,
    ptr::{null, null_mut},
};
use windows::Win32::{
    Foundation::HMODULE,
    Graphics::{Direct3D::*, Direct3D11::*},
};
use windows_sys::{
    Win32::System::LibraryLoader::*,
    core::{s, w},
};
const LAYER: &str = "VK_LAYER_GATEKIT_canary";

pub(super) fn inspect_gifs(files: &[PathBuf]) -> Result<Value> {
    use image::{AnimationDecoder, ImageDecoder, codecs::gif::GifDecoder};
    use sha2::{Digest, Sha256};
    use std::collections::HashSet;
    let mut reports = Vec::new();
    for path in files {
        let decoder = GifDecoder::new(io::BufReader::new(fs::File::open(path)?))?;
        let (width, height) = decoder.dimensions();
        if u64::from(width) * u64::from(height) > 33_177_600 {
            return Err("GIF dimensions exceed 8K".into());
        }
        let mut hashes = HashSet::new();
        let mut prior: Option<image::RgbaImage> = None;
        let mut delays = Vec::new();
        let mut changes = Vec::new();
        for frame in decoder.into_frames() {
            if delays.len() == 4096 {
                return Err("Too many GIF frames".into());
            }
            let frame = frame?;
            let (n, d) = frame.delay().numer_denom_ms();
            delays.push(f64::from(n) / f64::from(d));
            let rgba = frame.into_buffer();
            if rgba.dimensions() != (width, height) {
                return Err("Unexpected compositor size".into());
            }
            hashes.insert(Sha256::digest(rgba.as_raw()));
            if let Some(previous) = prior.replace(rgba) {
                let different = previous
                    .pixels()
                    .zip(prior.as_ref().unwrap().pixels())
                    .filter(|(p, q)| p != q)
                    .count();
                changes.push(different);
            }
        }
        if delays.is_empty() {
            return Err("Empty GIF".into());
        }
        reports.push(
            json!({"name":path.file_name().and_then(|s|s.to_str()),"width":width,
            "height":height,"frames":delays.len(),"unique":hashes.len(),
            "duration_ms":delays.iter().sum::<f64>(), "delays_ms":delays,"changed_pixels":changes}),
        );
    }
    Ok(Value::Array(reports))
}

/// Return module-relative candidates only. A game can use different
/// implementations even on this machine, so verify each live call site.
pub(super) fn dxgi() -> Result<Value> {
    use sha2::{Digest, Sha256};
    use windows::{
        Win32::Graphics::Dxgi::{Common::*, *},
        core::Interface,
    };
    let mut device = None;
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
            None,
        )?;
    }
    let device = device.ok_or("Missing device")?;
    let dx: IDXGIDevice = device.cast()?;
    let factory: IDXGIFactory2 = unsafe { dx.GetAdapter()?.GetParent()? };
    let desc = DXGI_SWAP_CHAIN_DESC1 {
        Width: 64,
        Height: 64,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        BufferCount: 2,
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        Scaling: DXGI_SCALING_STRETCH,
        SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
        AlphaMode: DXGI_ALPHA_MODE_IGNORE,
        ..Default::default()
    };
    let surface = unsafe { factory.CreateSwapChainForComposition(&device, &desc, None)? };
    let chain: IDXGISwapChain = surface.cast()?;
    let chain3: IDXGISwapChain3 = surface.cast()?;
    let base = unsafe { GetModuleHandleW(w!("dxgi.dll")) };
    let mut path = vec![0; 32768];
    let n = unsafe { GetModuleFileNameW(base, path.as_mut_ptr(), path.len() as u32) } as usize;
    if base.is_null() || n == 0 || n >= path.len() {
        return Err("DXGI identity unavailable".into());
    }
    let path = PathBuf::from(OsString::from_wide(&path[..n]));
    let sha = format!("{:x}", Sha256::digest(fs::read(&path)?));
    let rva = |address: usize| -> Result<usize> {
        let mut module = std::ptr::null_mut();
        if unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                    | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                address as *const u16,
                &mut module,
            )
        } == 0
            || module != base
        {
            return Err("Method outside DXGI".into());
        }
        Ok(address - base as usize)
    };
    let ten = unsafe {
        factory.CreateSwapChainForComposition(
            &device,
            &DXGI_SWAP_CHAIN_DESC1 {
                Format: DXGI_FORMAT_R10G10B10A2_UNORM,
                ..desc
            },
            None,
        )?
    };
    let ten: IDXGISwapChain3 = ten.cast()?;
    let calibration = declarations(&ten)?;
    Ok(
        json!({"sha256":sha,"image":path,"present":rva(chain.vtable().Present as usize)?,
        "declarations":calibration,"ten_table":rva(ten.vtable() as *const _ as usize)?,
        "present1":rva(surface.vtable().Present1 as usize)?,
        "resize":rva(chain.vtable().ResizeBuffers as usize)?,
        "set_color_space":rva(chain3.vtable().SetColorSpace1 as usize)?,
        "check_color_space":rva(chain3.vtable().CheckColorSpaceSupport as usize)?,
        "factory":rva(factory.vtable().CreateSwapChainForHwnd as usize)?}),
    )
}

/// Observe only our unattached swapchain. Retain offsets which track each
/// successful declaration in both directions, including a repeated default.
/// A matching sequence is a candidate, never a portable DXGI contract.
fn declarations(chain: &windows::Win32::Graphics::Dxgi::IDXGISwapChain3) -> Result<Value> {
    use windows::{Win32::Graphics::Dxgi::Common::DXGI_COLOR_SPACE_TYPE, core::Interface};
    use windows_sys::Win32::System::{
        Diagnostics::Debug::ReadProcessMemory, Threading::GetCurrentProcess,
    };
    let mut offsets = (0..512).collect::<Vec<usize>>();
    let mut expected = 0;
    let mut saw_pq = false;
    let mut steps = Vec::new();
    for requested in [None, Some(12), Some(1), Some(0), Some(1), Some(12), Some(0)] {
        let mut error = None;
        if let Some(n) = requested {
            match unsafe { chain.SetColorSpace1(DXGI_COLOR_SPACE_TYPE(n)) } {
                Ok(()) => {
                    expected = n as u32;
                    saw_pq |= n == 12;
                }
                Err(e) => error = Some(e.code().0),
            }
        }
        let mut words = [0u32; 512];
        let mut count = 0;
        // The COM object is kept alive and used on this thread. A bounded
        // OS copy handles inaccessible pages without creating a Rust slice
        // over an object of unknown size. Do not export the raw contents.
        if unsafe {
            ReadProcessMemory(
                GetCurrentProcess(),
                chain.as_raw(),
                words.as_mut_ptr().cast(),
                size_of_val(&words),
                &mut count,
            )
        } == 0
            || count != size_of_val(&words)
        {
            return Err(io::Error::last_os_error().into());
        }
        offsets.retain(|&i| words[i] == expected);
        steps.push(
            json!({"request":requested,"expected":expected,"error":error,"matches":offsets.len()}),
        );
    }
    if !saw_pq || expected != 0 {
        offsets.clear();
    }
    Ok(json!({"steps":steps,"offsets":offsets.into_iter().map(|i| i*4).collect::<Vec<_>>()}))
}

fn loaded() -> Result<bool> {
    let module = unsafe { GetModuleHandleW(w!("GateKit.dll")) };
    if module.is_null() {
        return Ok(false);
    }
    let mut path = vec![0; 32768];
    let len = unsafe { GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) } as usize;
    if !(1..path.len()).contains(&len)
        || Path::new(&OsString::from_wide(&path[..len])).canonicalize()?
            != Path::new("GateKit.dll").canonicalize()?
    {
        return Err("Unexpected GateKit module path".into());
    }
    Ok(true)
}

#[derive(Clone, Copy)]
#[repr(C)]
struct Layer {
    name: [u8; 256],
    spec: u32,
    version: u32,
    description: [u8; 256],
}

#[derive(Default)]
#[repr(C)]
struct InstanceInfo {
    kind: u32,
    next: *const c_void,
    flags: u32,
    application: *const c_void,
    layers: u32,
    layer_names: *const *const u8,
    extensions: u32,
    extension_names: *const *const u8,
}
type Enumerate = unsafe extern "system" fn(*mut u32, *mut Layer) -> i32;
type Create =
    unsafe extern "system" fn(*const InstanceInfo, *const c_void, *mut *mut c_void) -> i32;
type Destroy = unsafe extern "system" fn(*mut c_void, *const c_void);

fn vk() -> Result<Value> {
    // Use the system Vulkan loader in this one-shot child. The C layouts above
    // are VkLayerProperties and VkInstanceCreateInfo on Windows x64.
    unsafe {
        let api = LoadLibraryExW(w!("vulkan-1.dll"), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if api.is_null() {
            return Err(io::Error::last_os_error().into());
        }
        let enumerate: Enumerate = std::mem::transmute(
            GetProcAddress(api, s!("vkEnumerateInstanceLayerProperties"))
                .ok_or("Missing Vulkan enumeration")?,
        );
        let create: Create = std::mem::transmute(
            GetProcAddress(api, s!("vkCreateInstance")).ok_or("Missing Vulkan create")?,
        );
        let destroy: Destroy = std::mem::transmute(
            GetProcAddress(api, s!("vkDestroyInstance")).ok_or("Missing Vulkan destroy")?,
        );
        let mut n = 0;
        if enumerate(&mut n, null_mut()) != 0 {
            return Err("Layer query failed".into());
        }
        let mut layers = vec![
            Layer {
                name: [0; 256],
                spec: 0,
                version: 0,
                description: [0; 256]
            };
            n as usize
        ];
        if enumerate(&mut n, layers.as_mut_ptr()) != 0 {
            return Err("Layer enumeration failed".into());
        }
        let found = layers
            .iter()
            .take(n as usize)
            .any(|l| l.name.split(|b| *b == 0).next() == Some(LAYER.as_bytes()));
        let before = loaded()?;
        let info = InstanceInfo {
            kind: 1,
            ..Default::default()
        };
        let mut instance = null_mut();
        let rc = create(&info, null(), &mut instance);
        if rc != 0 {
            return Err(format!("vkCreateInstance returned {rc}").into());
        }
        let after = loaded();
        destroy(instance, null());
        Ok(
            json!({"vkResult":rc,"layerCountRequestedByApp":info.layers,"discovered":found,
            "loadedBeforeCreate":before,"loaded":after?}),
        )
    }
}

pub(super) fn probe(role: &str) -> Result<Value> {
    if loaded()? {
        return Err("Module loaded before graphics initialization".into());
    }
    if role == "vk" {
        return vk();
    }
    for (driver, name) in [
        (D3D_DRIVER_TYPE_HARDWARE, "hardware"),
        (D3D_DRIVER_TYPE_WARP, "warp"),
    ] {
        let mut device = None;
        let mut level = D3D_FEATURE_LEVEL::default();
        // The returned COM device stays alive until after the module check.
        if unsafe {
            D3D11CreateDevice(
                None,
                driver,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_FLAG(0),
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                Some(&mut level),
                None,
            )
        }
        .is_ok()
            && device.is_some()
        {
            return Ok(
                json!({"hr":0,"driver":name,"feature":format!("{:#x}",level.0),"loaded":loaded()?}),
            );
        }
    }
    Err("D3D11 device creation failed".into())
}

pub(super) fn run(root: &Path) -> Result<Value> {
    let source = env::current_exe()?.with_file_name("gatekit_vulkan_canary.dll");
    let mut manifest: Value =
        serde_json::from_str(include_str!("../../../../vulkan-canary/layer.json"))?;
    if manifest["layer"]["name"] != LAYER {
        return Err("Unexpected layer".into());
    }
    manifest["layer"]["library_path"] = json!(r".\GateKit.dll");
    let dll = root.join("GateKit.dll");
    fs::copy(source, &dll)?;
    fs::write(root.join("layer.json"), serde_json::to_vec(&manifest)?)?;
    let mut rows = Vec::new();
    for mode in [
        "vk-plain",
        "vk-discover",
        "vk-enable",
        "dx-plain",
        "dx-enable",
    ] {
        let mut cmd = fixture(mode.split_once('-').unwrap().0)?;
        for (name, _) in env::vars_os() {
            let upper = name.to_string_lossy().to_ascii_uppercase();
            if ["VK_LAYER", "VK_LOADER", "VK_INSTANCE", "GATEKIT_"]
                .iter()
                .any(|p| upper.starts_with(p))
            {
                cmd.env_remove(name);
            }
        }
        if !mode.ends_with("plain") {
            cmd.env("VK_LAYER_PATH", root);
        }
        if mode.ends_with("enable") {
            cmd.env("VK_LOADER_LAYERS_ENABLE", LAYER);
        }
        let mut row: Value = serde_json::from_str(&output(cmd.current_dir(root))?)?;
        row["case"] = json!(mode);
        rows.push(row);
    }
    Ok(json!({"layerSHA256":gatekit_game::digest(&dll)?,"results":rows}))
}
