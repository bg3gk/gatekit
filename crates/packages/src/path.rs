//! Portable checks for paths that must be valid on a Windows target.
use super::{invalid, io};
pub fn windows_component(s: &str) -> io::Result<()> {
    let stem = s
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_lowercase();
    if s.is_empty()
        || s.ends_with([' ', '.'])
        || s.chars()
            .any(|c| c.is_control() || r#"<>:"/\|?*"#.contains(c))
        || matches!(
            stem.as_str(),
            "con" | "prn" | "nul" | "aux" | "conin$" | "conout$"
        )
        || (stem.len() == 4
            && (stem.starts_with("lpt") || stem.starts_with("com"))
            && stem.as_bytes()[3].is_ascii_digit())
    {
        return Err(io::Error::other(format!("Invalid path component {s:?}")));
    }
    Ok(())
}

pub fn component(name: &str) -> io::Result<()> {
    windows_component(name)?;
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    if stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|s| matches!(s, "¹" | "²" | "³"))
        || name.encode_utf16().count() > 255
    {
        return Err(invalid(format!(
            "Reserved or oversized Windows name: {name}"
        )));
    }
    Ok(())
}

pub fn relative(name: &str) -> io::Result<()> {
    if name.len() > 4096 || name.split('/').count() > 64 {
        return Err(invalid("Package path is too long or deeply nested"));
    }
    for part in name.split('/') {
        component(part)?;
    }
    Ok(())
}

pub const LOADER: &str = "bin/bink2w64.dll";
pub const ORIGINAL_DLL: &str = "bin/bink2w64_original.dll";

pub fn package_target(name: &str, stock: impl FnOnce(&str) -> bool) -> io::Result<()> {
    if key(name)? != name {
        return Err(invalid("Use canonical private paths in the deploy table"));
    }
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".exe")
        || lower.ends_with(".com")
        || lower.ends_with(".sys")
        || lower.ends_with(".scr")
    {
        return Err(invalid("Executable deployment target is reserved"));
    }
    if let Some(bin) = lower.strip_prefix("bin/") {
        let leaf = bin.rsplit('/').next().unwrap();
        if matches!(
            leaf,
            "gatekit.dll"
                | "gatekitmedia.dll"
                | "galaxy64.dll"
                | "steam_api64.dll"
                | "bink2w64_original.dll"
                | "steam_appid.txt"
        ) || name != LOADER && stock(leaf)
        {
            return Err(invalid("Reserved game, store or GateKit library"));
        }
    } else if lower.ends_with(".dll") {
        return Err(invalid("Loader DLLs must target the private bin"));
    }
    Ok(())
}

pub fn key(name: &str) -> io::Result<String> {
    let name = name.replace('\\', "/");
    for part in name.split('/') {
        windows_component(part)?;
    }
    let lower = name.to_lowercase();
    if lower == "modsettings.lsx" {
        return Ok(lower);
    }
    let (folder, tail) = name
        .split_once('/')
        .ok_or_else(|| invalid("Expected bin/, Data/, Mods/ or modsettings.lsx"))?;
    let prefix = match folder.to_lowercase().as_str() {
        "bin"
            if !matches!(
                lower.as_str(),
                "bin/steam_appid.txt" | "bin/bg3.exe" | "bin/bg3_dx11.exe"
            ) =>
        {
            "bin"
        }
        "data"
            if tail.contains('/')
                && lower != "data/localization/language.lsx"
                && !lower.ends_with(".pak")
                && lower != "data/video/splash_logo_larian.bk2" =>
        {
            "Data"
        }
        "mods" if !tail.contains('/') && lower.ends_with(".pak") => "Mods",
        _ => {
            return Err(invalid(format!(
                "Reserved or invalid project destination: {name}"
            )));
        }
    };
    Ok(format!("{prefix}/{tail}"))
}
