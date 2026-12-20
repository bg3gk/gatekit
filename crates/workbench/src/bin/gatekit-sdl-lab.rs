//! Exercise the exact SDL shipped with the game without launching BG3.
//! Build Host, first and second in debug. Build sdk/examples/guest for
//! wasm32-unknown-unknown in release under the same Cargo target directory.
#[path = "gatekit-sdl-lab/failures.rs"]
mod failures;
use gatekit_game::{
    digest, packages,
    player::{BUILD, Plan, SDL_HASH},
};
use std::{
    env, fs, io,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Command,
};
use windows_sys::Win32::System::LibraryLoader::*;

const ORDER: [&str; 6] = [
    "gatekit/arcana",
    "gatekit/first",
    "gatekit/frost",
    "gatekit/lamp-guest",
    "gatekit/palette",
    "gatekit/second",
];

fn sdk_examples() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../sdk/examples")
}

fn stage(target: &Path, mods: &Path) -> io::Result<Vec<packages::Package>> {
    let sdk = sdk_examples();
    let mut staged = Vec::new();
    fs::create_dir(mods)?;
    for name in ["resources", "first", "overrides", "guest", "data", "second"] {
        let dest = mods.join(name);
        fs::create_dir(&dest)?;
        let src = sdk.join(name);
        fs::copy(src.join("manifest.toml"), dest.join("manifest.toml"))?;
        match name {
            "resources" | "overrides" => {
                fs::copy(src.join("Changes.toml"), dest.join("Changes.toml"))?;
                fs::create_dir(dest.join("Locales"))?;
                if name == "resources" {
                    fs::copy(src.join("Locales/en.json"), dest.join("Locales/en.json"))?;
                }
                fs::copy(src.join("Locales/ru.json"), dest.join("Locales/ru.json"))?;
            }
            "data" => {
                fs::create_dir(dest.join("Colors"))?;
                fs::copy(
                    src.join("Colors/default.toml"),
                    dest.join("Colors/default.toml"),
                )?;
            }
            "guest" => {
                fs::copy(
                    target.join("wasm32-unknown-unknown/release/lamp_guest.wasm"),
                    dest.join("GateKit_LampGuest.wasm"),
                )?;
            }
            _ => {
                let entry = if name == "first" {
                    "GateKit_First.dll"
                } else {
                    "GateKit_Second.dll"
                };
                fs::copy(
                    target.join("debug").join(format!("{name}.dll")),
                    dest.join(entry),
                )?;
            }
        }
        staged.push(packages::verify(&dest)?);
    }
    Ok(staged)
}

fn check_locales(staged: &[packages::Package]) -> io::Result<()> {
    for (tag, title, marker) in [
        ("en", "Arcane spells", "GateKitProbeGK-14"),
        ("ru", "Стихийная магия", "GateKitProbeFX-14"),
    ] {
        let sources = staged
            .iter()
            .filter_map(|p| {
                let locales = p.manifest.resources.get("locales")?;
                Some((p.manifest.id.as_str(), p.root.join(locales)))
            })
            .collect::<Vec<_>>();
        let catalog = gatekit_i18n::Catalog::load(
            tag,
            sources.iter().map(|(id, path)| (*id, path.as_path())),
        )
        .map_err(io::Error::other)?;
        let errors = catalog.diagnostics();
        if !errors.is_empty()
            || catalog.text("gatekit/arcana", "spells.title") != title
            || catalog.text("gatekit/arcana", "marker") != marker
        {
            return Err(io::Error::other(format!(
                "Unexpected {tag} catalog: {errors:?}"
            )));
        }
    }
    Ok(())
}

fn load_sdl(sdl: &Path) -> io::Result<windows_sys::Win32::Foundation::HMODULE> {
    if digest(sdl)? != SDL_HASH {
        return Err(io::Error::other("Unexpected SDL build"));
    }
    let wide: Vec<_> = sdl.as_os_str().encode_wide().chain([0]).collect();
    unsafe {
        let module = LoadLibraryExW(
            wide.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        );
        if module.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(module)
    }
}

fn child(sdl: &Path) -> io::Result<()> {
    let module = load_sdl(sdl)?;
    unsafe {
        macro_rules! get {
            ($name:literal,$ty:ty) => {{
                let address = GetProcAddress(module, concat!($name, "\0").as_ptr())
                    .ok_or_else(io::Error::last_os_error)?;
                std::mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(address)
            }};
        }
        let init = get!("SDL_Init", unsafe extern "C" fn(u32) -> i32);
        let poll = get!("SDL_PollEvent", unsafe extern "C" fn(*mut u8) -> i32);
        let push = get!("SDL_PushEvent", unsafe extern "C" fn(*mut u8) -> i32);
        let quit = get!("SDL_Quit", unsafe extern "C" fn());
        if init(0x4000) != 0 {
            return Err(io::Error::other("SDL events initialization failed"));
        }
        let mut event = [0u64; 7];
        event[0] = 0x8000;
        if push(event.as_mut_ptr().cast()) != 1
            || poll(event.as_mut_ptr().cast()) != 1
            || event[0] as u32 != 0x8000
        {
            return Err(io::Error::other("SDL event round trip failed"));
        }
        let _ = poll(std::ptr::null_mut());
        quit();
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let exe = env::current_exe()?;
    let bin = exe.parent().unwrap();
    let args: Vec<_> = env::args_os().skip(1).collect();
    if let [flag, sdl] = args.as_slice()
        && flag == "--child"
    {
        return child(Path::new(sdl));
    }
    if let [flag, sdl] = args.as_slice()
        && flag == "--local"
    {
        return failures::check_local_child(Path::new(sdl));
    }
    if let [flag, sdl, case] = args.as_slice()
        && flag == "--failure"
    {
        return failures::observe(Path::new(sdl), case);
    }
    let [sdl] = args.as_slice() else {
        return Err(io::Error::other("Expected a verified SDL2.dll path"));
    };
    if !cfg!(debug_assertions) {
        return Err(io::Error::other("Run the debug test host"));
    }
    let target = bin.parent().unwrap();
    let root = target.join(format!("gatekit-sdl-lab-{}", std::process::id()));
    let _route = gatekit_game::player::hold_route(target)?;
    fs::create_dir(&root)?;
    let state = root.join("Profile Ω");
    let mods = root.join("GateKitMods");
    fs::create_dir(&state)?;
    let staged = stage(target, &mods)?;
    packages::select(
        &mods,
        &state,
        staged.iter().map(|p| p.manifest.id.as_str()),
        true,
    )?;
    let catalog = packages::catalog(&mods, &state, BUILD)?;
    if !catalog.disabled.is_empty()
        || !catalog
            .packages
            .iter()
            .map(|p| p.manifest.id.as_str())
            .eq(ORDER)
    {
        return Err(io::Error::other(format!("{:?}", catalog.disabled)));
    }
    check_locales(&catalog.packages)?;
    let runtime = bin.join("gatekit_host.dll");
    let sdl = Path::new(sdl).canonicalize()?;
    failures::check(&exe, &sdl, &runtime, &state, &mods)?;
    let plan = gatekit_game::player::prepare(exe.clone(), state.clone(), mods, &catalog.packages)?;
    let mut child = Command::new(&exe)
        .arg("--child")
        .arg(&sdl)
        .env("GATEKIT_SESSION", &plan.session)
        .env("GATEKIT_PLAN", plan.file())
        .env_remove("GATEKIT_PROFILE")
        .current_dir(bin)
        .env(
            "SDL_DYNAMIC_API",
            if gatekit_game::launch::needs_local_runtime(&runtime) {
                Path::new(r".\gatekit_host.dll")
            } else {
                &runtime
            },
        )
        .spawn()?;
    let status = child.wait()?;
    if !status.success() {
        return Err(io::Error::other(format!("SDL fixture failed: {status}")));
    }
    let ready = plan.confirmed(child.id())?;
    println!("{ready:?}");
    if ready.loaded != ORDER || !ready.errors.is_empty() {
        return Err(io::Error::other("Plugin activation failed"));
    }
    let started = format!("First Light on build {BUILD}");
    for (id, expected) in [
        (
            "first",
            &[
                started.as_str(),
                "Suggested brightness 0.25",
                "Suggested brightness 0.75",
            ][..],
        ),
        ("second", &["Observer ready"]),
    ] {
        let path = state.join("Mods/gatekit").join(id).join("plugin.log");
        if !fs::read_to_string(&path)?
            .lines()
            .eq(expected.iter().copied())
        {
            return Err(io::Error::other(format!("Unexpected callback for {id}")));
        }
    }
    drop(plan);
    gatekit_game::validate_tree(&root, true)?;
    fs::remove_dir_all(root)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_master_and_russian_override_load_without_game_files() -> io::Result<()> {
        let sdk = sdk_examples();
        check_locales(&[
            packages::verify(&sdk.join("resources"))?,
            packages::verify(&sdk.join("overrides"))?,
        ])
    }

    #[test]
    #[ignore = "build debug first and second and the release Wasm guest under CARGO_TARGET_DIR"]
    fn staged_packages_resolve_the_native_and_wasm_listeners() -> io::Result<()> {
        let target = env::var_os("CARGO_TARGET_DIR")
            .ok_or_else(|| io::Error::other("Set CARGO_TARGET_DIR"))?;
        let target = std::path::absolute(target)?;
        let _route = gatekit_game::player::hold_route(&target)?;
        let mods = target.join(format!("sdl-packages-{}", std::process::id()));
        let staged = stage(&target, &mods)?;
        let report = packages::operations(&staged);
        let localized = check_locales(&staged);
        gatekit_game::validate_tree(&mods, true)?;
        fs::remove_dir_all(mods)?;
        localized?;
        assert!(staged.iter().map(|p| p.manifest.id.as_str()).eq(ORDER));
        assert!(report.blocked.is_empty(), "{:?}", report.blocked);
        assert_eq!(report.links.len(), 2);
        for link in report.links {
            assert_eq!(link.status, packages::contracts::Status::Available);
            assert_eq!(link.provider.as_deref(), Some("gatekit/first"));
        }
        Ok(())
    }
}
