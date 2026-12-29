use crate::{Job, updates};
use serde_json::{Value, json};
use std::{
    env,
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    process::Command,
};
use windows_sys::Win32::{System::Registry::*, UI::WindowsAndMessaging::*};
use windows_sys::core::w;

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum Tool {
    Tadpole,
    Candlekeep,
    Dev,
    I18n,
}
pub fn tool(input: &[OsString]) -> io::Result<i32> {
    use clap::ValueEnum;
    let (tool, args) = input
        .split_first()
        .ok_or_else(|| io::Error::other("Missing tool name"))?;
    let name = Tool::from_str(&tool.to_string_lossy(), false).map_err(io::Error::other)?;
    let settings = updates::settings(None)?;
    let exe = Path::new(settings["tools"].as_str().unwrap()).join(match name {
        Tool::Tadpole => "tadpole.exe",
        Tool::Candlekeep => "candlekeep.exe",
        Tool::Dev => "gatekit-dev.exe",
        Tool::I18n => "gatekit-i18n.exe",
    });
    if !exe.is_absolute() || !exe.is_file() {
        return Err(io::Error::other(format!(
            "Missing {}. Run gatekit tools install",
            exe.display()
        )));
    }
    Ok(Command::new(exe).args(args).status()?.code().unwrap_or(1))
}

#[derive(Clone, Copy, clap::Subcommand, PartialEq)]
pub enum PathAction {
    Add,
    Remove,
    Status,
}

fn read() -> io::Result<(String, u32)> {
    let mut buf = [0u16; 32768];
    let mut size = size_of_val(&buf) as u32;
    let mut kind = 0;
    // Keep expandable strings unexpanded and preserve unrelated entries byte for byte.
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Environment"),
            w!("Path"),
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND,
            &mut kind,
            buf.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if result == 2 {
        return Ok((String::new(), REG_EXPAND_SZ));
    }
    if result != 0 {
        return Err(io::Error::from_raw_os_error(result as i32));
    }
    let value = String::from_utf16(&buf[..(size as usize / 2).saturating_sub(1)])
        .map_err(io::Error::other)?;
    if value.contains('\0') {
        return Err(io::Error::other("Invalid PATH"));
    }
    Ok((value, kind))
}
fn contains(value: &str, folder: &str) -> bool {
    value.split(';').any(|s| {
        s.trim_matches('"')
            .trim_end_matches('\\')
            .eq_ignore_ascii_case(folder)
    })
}
fn change(value: &str, folder: &str, action: PathAction) -> io::Result<String> {
    if folder.contains([';', '%']) {
        return Err(io::Error::other(
            "Manager path contains a PATH delimiter or expansion",
        ));
    }
    match action {
        PathAction::Add if !contains(value, folder) => Ok(if value.is_empty() {
            folder.into()
        } else {
            format!("{value};{folder}")
        }),
        PathAction::Remove => Ok(value
            .split(';')
            .filter(|s| !contains(s, folder))
            .collect::<Vec<_>>()
            .join(";")),
        _ => Ok(value.into()),
    }
}
pub fn path(action: PathAction) -> io::Result<Value> {
    let exe = env::current_exe()?;
    let folder = exe
        .parent()
        .unwrap()
        .to_str()
        .ok_or_else(|| io::Error::other("Non-Unicode Manager path"))?
        .trim_start_matches(r"\\?\");
    if !Path::new(folder).join("gatekit.exe").is_file() {
        return Err(io::Error::other("Missing gatekit.exe beside Manager"));
    }
    let (value, kind) = read()?;
    let next = change(&value, folder, action)?;
    let conflicts: Vec<_> = env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .map(|p| p.join("gatekit.exe"))
        .filter(|p| p.is_file() && p.canonicalize().ok() != exe.canonicalize().ok())
        .collect();
    if next != value {
        let data: Vec<_> = next.encode_utf16().chain([0]).collect();
        if data.len() > 32767 || read()? != (value.clone(), kind) {
            return Err(io::Error::other(
                "PATH too long or changed during registration",
            ));
        }
        // HKCU only. Notify desktop shells without waiting on an unresponsive window indefinitely.
        let result = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                w!("Environment"),
                w!("Path"),
                kind,
                data.as_ptr().cast(),
                (data.len() * 2) as u32,
            )
        };
        if result != 0 {
            return Err(io::Error::from_raw_os_error(result as i32));
        }
        unsafe {
            SendMessageTimeoutW(
                HWND_BROADCAST,
                WM_SETTINGCHANGE,
                0,
                w!("Environment") as isize,
                SMTO_ABORTIFHUNG,
                1000,
                std::ptr::null_mut(),
            );
        }
    }
    Ok(
        json!({"directory":folder,"registered":contains(&next,folder),"changed":next!=value,"other_installations":conflicts,"restart_terminal":next!=value}),
    )
}
fn rustup() -> PathBuf {
    let home = env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| env::home_dir().unwrap_or_default().join(".cargo"));
    home.join("bin/rustup.exe")
}
fn channel() -> io::Result<String> {
    let input = include_str!("../../../rust-toolchain.toml");
    let config = input.parse::<toml::Table>().map_err(io::Error::other)?;
    let version = config
        .get("toolchain")
        .and_then(|t| t.get("channel"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| io::Error::other("Expected a pinned Rust channel"))?;
    Ok(semver::Version::parse(version)
        .map_err(io::Error::other)?
        .to_string())
}
fn windows_tools() -> (bool, bool) {
    let base = PathBuf::from(env::var_os("ProgramFiles(x86)").unwrap_or_default());
    let msvc = Command::new(base.join("Microsoft Visual Studio/Installer/vswhere.exe"))
        .args([
            "-latest",
            "-products",
            "*",
            "-requires",
            "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
            "-property",
            "installationPath",
        ])
        .output()
        .is_ok_and(|v| v.status.success() && !v.stdout.is_empty());
    let sdk = fs::read_dir(base.join("Windows Kits/10/Lib")).is_ok_and(|items| {
        items.flatten().any(|e| {
            e.path().join("um/x64/kernel32.lib").is_file()
                && e.path().join("ucrt/x64/ucrt.lib").is_file()
        })
    });
    (msvc, sdk)
}
const WASM: &str = "wasm32-unknown-unknown";

fn wasm_installed(toolchain: &str) -> bool {
    Command::new(rustup())
        .env("RUSTUP_AUTO_INSTALL", "0")
        .args(["target", "list", "--installed", "--toolchain", toolchain])
        .output()
        .is_ok_and(|out| {
            out.status.success()
                && String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .any(|t| t == WASM)
        })
}

pub fn diagnostics() -> Value {
    let (msvc, sdk) = windows_tools();
    let version = channel().unwrap_or_default();
    let toolchain = format!("{version}-x86_64-pc-windows-msvc");
    let available = |name: &str| {
        !version.is_empty()
            && Command::new(rustup())
                .env("RUSTUP_AUTO_INSTALL", "0")
                .args(["which", "--toolchain", &toolchain, name])
                .output()
                .is_ok_and(|o| {
                    o.status.success()
                        && PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()).is_file()
                })
    };
    let rust = available("rustc");
    let cargo = available("cargo");
    let wasm = rust && wasm_installed(&toolchain);
    let native = rust && cargo && msvc && sdk;
    json!({
        "ready": native && wasm, "native_ready": native, "wasm_ready": wasm && cargo,
        "rust":rust, "cargo":cargo, "wasm_target":wasm, "channel":version,
        "msvc":msvc, "windows_sdk":sdk, "path":path(PathAction::Status).ok()
    })
}
fn install(cmd: &mut Command) -> io::Result<()> {
    let status = cmd.status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("Installer exited with {status}")))
    }
}
pub(super) fn setup(job: &Job) -> io::Result<Value> {
    let version = channel()?;
    let winget = PathBuf::from(
        env::var_os("LOCALAPPDATA").ok_or_else(|| io::Error::other("LocalAppData unavailable"))?,
    )
    .join("Microsoft/WindowsApps/winget.exe");
    if windows_tools() != (true, true) {
        job.step("Installing MSVC and the Windows SDK")?;
        install(Command::new(&winget).args(["install","--exact","--id","Microsoft.VisualStudio.2022.BuildTools","--source","winget","--override","--wait --passive --norestart --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"]))?;
    }
    if !rustup().is_file() {
        job.step("Installing rustup")?;
        install(Command::new(&winget).args([
            "install",
            "--exact",
            "--id",
            "Rustlang.Rustup",
            "--source",
            "winget",
        ]))?;
    }
    let toolchain = format!("{version}-x86_64-pc-windows-msvc");
    let installed = Command::new(rustup())
        .args([
            "component",
            "list",
            "--installed",
            "--toolchain",
            &toolchain,
        ])
        .output()?;
    let names = String::from_utf8_lossy(&installed.stdout);
    if !installed.status.success()
        || !["cargo", "rustc", "rustfmt", "clippy"]
            .iter()
            .all(|c| names.lines().any(|line| line.starts_with(&format!("{c}-"))))
    {
        job.step("Preparing the project Rust toolchain")?;
        install(Command::new(rustup()).args([
            "toolchain",
            "install",
            &toolchain,
            "--profile",
            "minimal",
            "--component",
            "cargo,rustfmt,clippy",
        ]))?;
    }
    if !wasm_installed(&toolchain) {
        job.step("Installing the Rust WebAssembly target")?;
        install(Command::new(rustup()).args(["target", "add", WASM, "--toolchain", &toolchain]))?;
    }
    let state = diagnostics();
    if state["ready"] != true {
        return Err(io::Error::other(format!(
            "Incomplete development environment: {state}"
        )));
    }
    Ok(json!({"path":path(PathAction::Add)?,"channel":version}))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserve_other_entries() -> io::Result<()> {
        let original = r"%USERPROFILE%\bin;E:\GateKit2;;C:\Tools";
        let folder = r"E:\GateKit";
        let added = change(original, folder, PathAction::Add)?;
        assert_eq!(change(&added, r"e:\gatekit", PathAction::Add)?, added);
        assert_eq!(change(&added, folder, PathAction::Remove)?, original);
        assert!(change(original, "a;b", PathAction::Add).is_err());
        Ok(())
    }
}
