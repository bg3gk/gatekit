//! Inspect the Toolkit's CLR metadata through Windows. No assembly is executed.
use super::*;
use std::{
    ffi::{CStr, c_void},
    io::{Read, Seek, SeekFrom},
    ptr::{null, null_mut},
};
use windows::{
    Win32::System::{ClrHosting::*, WinRT::Metadata::*},
    core::{HSTRING, Interface, PCWSTR},
};

fn managed(path: &Path) -> Result<bool> {
    // Managed assemblies include both PE32 and PE32+ images.
    let mut file = fs::File::open(path)?;
    let mut dos = [0; 64];
    file.read_exact(&mut dos)?;
    if !dos.starts_with(b"MZ") {
        return Ok(false);
    }
    file.seek(SeekFrom::Start(
        u32::from_le_bytes(dos[60..].try_into()?) as u64
    ))?;
    let mut pe = [0; 26];
    file.read_exact(&mut pe)?;
    if !pe.starts_with(b"PE\0\0") {
        return Ok(false);
    }
    let directories = match u16::from_le_bytes(pe[24..].try_into()?) {
        0x10b => 96,
        0x20b => 112,
        _ => return Ok(false),
    };
    if u16::from_le_bytes(pe[20..22].try_into()?) < directories + 15 * 8 {
        return Ok(false);
    }
    file.seek(SeekFrom::Current(i64::from(directories + 14 * 8 - 2)))?;
    let mut raw = [0; 4];
    file.read_exact(&mut raw)?;
    Ok(u32::from_le_bytes(raw) != 0)
}

fn tokens(
    mut next: impl FnMut(*mut *mut c_void, *mut u32, *mut u32) -> windows::core::Result<()>,
    close: impl FnOnce(*mut c_void),
) -> Result<Vec<u32>> {
    let mut handle = null_mut();
    let mut result = Vec::new();
    let mut page = [0; 64];
    let mut used = 0;
    loop {
        if let Err(e) = next(&mut handle, page.as_mut_ptr(), &mut used) {
            if !handle.is_null() {
                close(handle);
            }
            return Err(e.into());
        }
        result.extend_from_slice(&page[..used as usize]);
        if used < 64 {
            break;
        }
    }
    if !handle.is_null() {
        close(handle)
    }
    Ok(result)
}

fn references_editor(metadata: &IMetaDataImport) -> Result<bool> {
    let assembly: IMetaDataAssemblyImport = metadata.cast()?;
    // The metadata scope owns all tokens. Supply a local UTF-16 buffer for each name.
    unsafe {
        let refs = tokens(
            |h, p, n| assembly.EnumAssemblyRefs(h, p, 64, n),
            |h| assembly.CloseEnum(h),
        )?;
        for token in refs {
            let mut name = [0; 512];
            let mut len = 0;
            assembly.GetAssemblyRefProps(
                token,
                null(),
                null_mut(),
                Some(&mut name),
                &mut len,
                null_mut(),
                null(),
                null_mut(),
                null_mut(),
            )?;
            if String::from_utf16(
                name.get(..len.saturating_sub(1) as usize)
                    .ok_or("Long assembly name")?,
            )? == "EditorFramework"
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn typename(metadata: &IMetaDataImport, token: u32) -> Result<String> {
    let mut raw = null_mut();
    // The null-terminated metadata string is valid until the importer closes.
    unsafe {
        metadata.GetNameFromToken(token, &mut raw)?;
        if raw.is_null() {
            return Err("Missing token name".into());
        }
        Ok(CStr::from_ptr(raw).to_str()?.to_owned())
    }
}

fn number(input: &mut &[u8]) -> Result<u32> {
    let first = input.split_off_first().ok_or("Missing signature byte")?;
    let (mut value, tail) = match first {
        0..=127 => (*first as u32, 0),
        128..=191 => ((first & 63) as u32, 1),
        192..=223 => ((first & 31) as u32, 3),
        _ => return Err("Invalid compressed metadata integer".into()),
    };
    for b in input.split_off(..tail).ok_or("Incomplete signature")? {
        value = (value << 8) | *b as u32;
    }
    Ok(value)
}

fn sig_type(metadata: &IMetaDataImport, input: &mut &[u8]) -> Result<String> {
    match number(input)? {
        2 => Ok("Boolean".into()),
        14 => Ok("String".into()),
        17 | 18 => {
            let token = number(input)?;
            let kind = match token & 3 {
                0 => 0x02000000,
                1 => 0x01000000,
                _ => return Err("Unsupported metadata type token".into()),
            };
            typename(metadata, kind | (token >> 2))
        }
        21 => {
            let base = sig_type(metadata, input)?;
            if number(input)? != 1 {
                return Err("Unexpected generic arity".into());
            }
            let item = sig_type(metadata, input)?;
            Ok(format!("{base}[{item}]"))
        }
        _ => Err("Unsupported editor property signature".into()),
    }
}

fn inspect(metadata: &IMetaDataImport, ty: &str, api: &mut Value) -> Result<()> {
    // Scope, signature pointers and enumerated tokens all belong to this same
    // read-only metadata import. Convert names and signatures before returning.
    unsafe {
        let mut td = 0;
        metadata.FindTypeDefByName(&HSTRING::from(ty), 0, &mut td)?;
        if ty == "EditorFramework.Plugins.IPlugin" {
            let methods = tokens(
                |h, p, n| metadata.EnumMethods(h, td, p, 64, n),
                |h| metadata.CloseEnum(h),
            )?;
            api[ty] = json!(
                methods
                    .into_iter()
                    .map(|t| typename(metadata, t))
                    .collect::<Result<Vec<_>>>()?
            );
        } else if ty == "EoCPlugin.MScriptList" {
            let mut base = 0;
            metadata.GetTypeDefProps(td, None, null_mut(), null_mut(), &mut base)?;
            let (mut raw, mut len) = (null_mut(), 0);
            metadata.GetTypeSpecFromToken(base, &mut raw, &mut len)?;
            if raw.is_null() {
                return Err("Missing generic signature".into());
            }
            let mut input = std::slice::from_raw_parts(raw, len as usize);
            api[format!("{ty}.Base")] = json!(sig_type(metadata, &mut input)?);
        } else {
            let properties = tokens(
                |h, p, n| metadata.EnumProperties(h, td, p, 64, n),
                |h| metadata.CloseEnum(h),
            )?;
            for token in properties {
                let (mut raw, mut len) = (null_mut(), 0);
                let mut buf = [0; 256];
                let mut count = 0;
                metadata.GetPropertyProps(
                    token,
                    null_mut(),
                    PCWSTR(buf.as_mut_ptr()),
                    buf.len() as u32,
                    &mut count,
                    null_mut(),
                    &mut raw,
                    &mut len,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    0,
                    null_mut(),
                )?;
                let key = String::from_utf16(
                    buf.get(..count.saturating_sub(1) as usize)
                        .ok_or("Long property name")?,
                )?;
                if !matches!(
                    key.as_str(),
                    "Scripts" | "ResourceID" | "Parameters" | "HardcoreOnly"
                ) {
                    continue;
                }
                if raw.is_null() {
                    return Err("Missing property signature".into());
                }
                let mut input = std::slice::from_raw_parts(raw, len as usize);
                if number(&mut input)? & 15 != 8 || number(&mut input)? != 0 {
                    return Err("Unexpected indexed property".into());
                }
                api[format!("{ty}.{key}")] = json!(sig_type(metadata, &mut input)?);
            }
        }
    }
    Ok(())
}

pub(super) fn read(toolkit: &Path) -> Result<Value> {
    let mut api = json!({});
    let (mut count, mut glasses) = (0, false);
    // The Framework dispenser also accepts legacy interop metadata found in
    // the Toolkit. The WinRT-only dispenser rejects some of those assemblies.
    let dispenser: IMetaDataDispenser = unsafe {
        let host: ICLRMetaHost = CLRCreateInstance(&CLSID_CLRMetaHost)?;
        let runtime: ICLRRuntimeInfo = host.GetRuntime(windows::core::w!("v4.0.30319"))?;
        runtime.GetInterface(&CLSID_CorMetaDataDispenser)?
    };
    for item in fs::read_dir(toolkit)? {
        let path = item?.path();
        if !path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("dll") || e.eq_ignore_ascii_case("exe"))
            || !managed(&path)?
        {
            continue;
        }
        let scope = unsafe {
            dispenser
                .OpenScope(&HSTRING::from(path.as_os_str()), 0, &IMetaDataImport::IID)
                .map_err(|e| format!("Reading metadata for {} ({e})", path.display()))?
        };
        let metadata: IMetaDataImport = scope.cast()?;
        let file = path.file_name().ok_or("Missing Toolkit filename")?;
        if references_editor(&metadata)
            .map_err(|e| format!("Assembly references in {} ({e})", path.display()))?
        {
            count += 1;
            glasses |= file.eq_ignore_ascii_case("Glasses.exe");
        }
        if file.eq_ignore_ascii_case("EditorFramework.dll") {
            inspect(&metadata, "EditorFramework.Plugins.IPlugin", &mut api)
                .map_err(|e| format!("Reading IPlugin ({e})"))?;
        } else if file.eq_ignore_ascii_case("EoCPlugin.dll") {
            for ty in [
                "EoCPlugin.ModSettings",
                "EoCPlugin.MScriptList",
                "EoCPlugin.MScript",
            ] {
                inspect(&metadata, ty, &mut api).map_err(|e| format!("Reading {ty} ({e})"))?;
            }
        }
    }
    Ok(
        json!({"referencesEditorFramework":count,"glassesReferencesEditorFramework":glasses,"editorApi":api}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn decode_metadata_widths() -> Result<()> {
        let mut source = &[127, 128, 128, 192, 0, 64, 0, 255][..];
        assert_eq!(number(&mut source)?, 127);
        assert_eq!(number(&mut source)?, 128);
        assert_eq!(number(&mut source)?, 16384);
        assert!(number(&mut source).is_err());
        assert!(number(&mut source).is_err());
        Ok(())
    }
}
