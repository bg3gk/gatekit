//! Save operations use real slot directories. Never traverse arbitrary folders
//! for deletion or overwrite a different save with a colliding slot name.
use super::*;
use crate::{
    move_new, packages,
    profile_shot::{drive_path, pin},
    profiles::{self, Access},
    validate_private_handle,
};
use sha2::{Digest, Sha256};
use std::{fs::File, io::Write, process::Command};

pub(super) fn story(a: &Access) -> io::Result<PathBuf> {
    profile::resolve(&a.player.join("PlayerProfiles/Public/Savegames/Story"))
}
pub(super) use gatekit_session::saves::{archive_path, slot};
struct Selection {
    name: String,
    members: Vec<(PathBuf, File)>,
    bytes: u64,
}

fn select(story: &Path, name: &str, deleting: bool) -> io::Result<Selection> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_SHARE_READ,
    };
    let root = slot(story, name)?;
    let archive = archive_path(&root)?;
    let mut bytes = 0u64;
    let mut members = Vec::new();
    for p in entries(&root)? {
        if p != archive
            && !(p.file_stem() == archive.file_stem()
                && ["webp", "png", "jpg", "dds"]
                    .iter()
                    .any(|ext| extension(&p, ext)))
        {
            return Err(fail(&format!(
                "Unrecognized file in {name}. Review it in Explorer before changing this slot."
            )));
        }
        let file = if deleting {
            File::options()
                .read(true)
                .share_mode(FILE_SHARE_READ)
                .access_mode(FILE_GENERIC_READ | DELETE)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(&p)?
        } else {
            pin(&p, false)?
        };
        validate_private_handle(&file, &p)?;
        bytes = bytes
            .checked_add(file.metadata()?.len())
            .ok_or_else(|| fail("Invalid slot size"))?;
        members.push((p, file));
    }
    Ok(Selection {
        name: name.into(),
        members,
        bytes,
    })
}

pub fn open(root: &Path, name: Option<&str>) -> io::Result<Value> {
    let ac = crate::appcontainer::Container::reopen(root)?;
    let story = profile::resolve(&ac.player().join("PlayerProfiles/Public/Savegames/Story"))?;
    let target = match name {
        Some(s) => slot(&story, s)?,
        None => story,
    };
    let path = drive_path(&target)?;
    Command::new("explorer.exe").arg(&path).spawn()?;
    Ok(json!({"path":path}))
}

pub fn import(root: &Path, path: &Path, step: Step<'_>) -> io::Result<Value> {
    profiles::import_observed(root, None, Some(path), step)
}
pub fn copy(root: &Path, name: &str, destination: &Path, step: Step<'_>) -> io::Result<Value> {
    let a = Access::lock(root)?;
    let story = story(&a)?;
    let _pins = select(&story, name, false)?;
    import(destination, &story.join(name), step)
}

pub fn export(root: &Path, name: &str, output: &Path, step: Step<'_>) -> io::Result<Value> {
    let a = Access::lock(root)?;
    let source = select(&story(&a)?, name, false)?;
    let folder = ensure_dir(output)?;
    let dest = folder.join(name);
    if dest.try_exists()? {
        return Err(fail("The export destination already has this slot"));
    }
    let temp = ensure_dir(&a.root.join("GateKit/Temp"))?.join(profile::unique()?);
    let staging = if folder.components().next() == temp.components().next() {
        temp
    } else {
        dest.clone()
    };
    fs::create_dir(&staging)?;
    let mut created = Vec::new();
    let result = (|| {
        for (src, mut file) in source.members {
            let dst = staging.join(src.file_name().unwrap());
            packages::write_new(&dst, |out| transfer(&mut file, out, step, name).map(drop))?;
            created.push(dst);
        }
        step("Publishing save slot")?;
        if staging != dest {
            move_new(&staging, &dest)?;
        }
        Ok(json!({"slot":name,"path":dest,"bytes":source.bytes}))
    })();
    if result.is_err() {
        for path in created {
            validate_writable_file(&path)?;
            fs::remove_file(path)?;
        }
        fs::remove_dir(staging)?;
    }
    result
}

pub fn delete(
    root: &Path,
    names: &[String],
    campaign: Option<&str>,
    confirm: Option<&str>,
    step: Step<'_>,
) -> io::Result<Value> {
    let a = Access::lock(root)?;
    let story = story(&a)?;
    let mut requested = names.iter().cloned().collect::<BTreeSet<_>>();
    if let Some(id) = campaign {
        let group = super::saves::campaign_slots(&story, id, step)?;
        if group.is_empty() {
            return Err(fail("No verified saves in the selected campaign"));
        }
        requested.extend(group);
    }
    if requested.is_empty() {
        return Err(fail("Choose at least one slot or campaign"));
    }
    remove_slots(&a.root, &story, &requested, confirm, step)
}

fn remove_slots(
    root: &Path,
    story: &Path,
    requested: &BTreeSet<String>,
    confirm: Option<&str>,
    step: Step<'_>,
) -> io::Result<Value> {
    let mut slots = Vec::new();
    let mut bytes = 0;
    let mut hash = Sha256::new();
    hash.update(root.as_os_str().as_encoded_bytes());
    for name in requested {
        let item = select(story, name, confirm.is_some())?;
        for (path, file) in &item.members {
            hash.update(path.as_os_str().as_encoded_bytes());
            hash.update([0]);
            let mut data = Sha256::new();
            transfer(file, &mut data, step, name)?;
            hash.update(data.finalize());
        }
        bytes += item.bytes;
        slots.push(item);
    }
    let token = format!("{:x}", hash.finalize());
    let Some(confirmation) = confirm else {
        return Ok(json!({"slots":requested,"bytes":bytes,"token":token,"deleted":false}));
    };
    if confirmation != token {
        return Err(fail(
            "Selection changed. Review the current slots and size before deleting.",
        ));
    }
    // Mark the exact reviewed handles, never reopened paths. If Windows
    // refuses a file, undo the previous marks before releasing any handle.
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_DISPOSITION_INFO, FileDispositionInfo, SetFileInformationByHandle,
    };
    let mark = |file: &File, delete: bool| -> io::Result<()> {
        let info = FILE_DISPOSITION_INFO { DeleteFile: delete };
        // The handle and the buffer remain alive throughout this synchronous call.
        if unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                FileDispositionInfo,
                (&raw const info).cast(),
                size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    };
    step("Deleting reviewed saves")?;
    let mut pending = Vec::new();
    for (_, file) in slots.iter().flat_map(|s| &s.members) {
        if let Err(e) = mark(file, true) {
            for earlier in pending {
                mark(earlier, false)?;
            }
            return Err(e);
        }
        pending.push(file);
    }
    for item in slots {
        drop(item.members);
        fs::remove_dir(story.join(item.name))?;
    }
    Ok(json!({"slots":requested,"bytes":bytes,"deleted":true}))
}

pub fn preview(root: &Path, name: &str, output: Option<&Path>) -> io::Result<Value> {
    let a = Access::lock(root)?;
    let slot = slot(&story(&a)?, name)?;
    let path = archive_path(&slot)?;
    let bytes = super::saves::image(&path)?;
    let decoded = artwork::decode(&bytes)?;
    let mut png = io::Cursor::new(Vec::new());
    decoded
        .thumbnail(960, 540)
        .write_to(&mut png, image::ImageFormat::Png)
        .map_err(io::Error::other)?;
    let bytes = png.into_inner();
    let path = if let Some(target) = output {
        let target = std::path::absolute(target)?;
        profile::resolve(
            target
                .parent()
                .ok_or_else(|| fail("Expected an output file"))?,
        )?;
        packages::write_new(&target, |f| f.write_all(&bytes))?;
        target
    } else {
        let cache = ensure_dir(&a.root.join("GateKit/Cache/Saves"))?;
        let hash = format!("{:x}", Sha256::digest(&bytes));
        let target = cache.join(format!("{hash}.png"));
        if !target.try_exists()? {
            packages::write_new(&target, |f| f.write_all(&bytes))?;
        }
        validate_writable_file(&target)?;
        if crate::digest(&target)? != hash {
            return Err(fail("Unexpected save cache contents"));
        }
        let mut list = Vec::new();
        for old in entries(&cache)? {
            if old != target
                && extension(&old, "png")
                && old.file_stem().is_some_and(|h| h.len() == 64)
            {
                list.push((checked(&old)?.modified()?, old));
            }
        }
        list.sort();
        for (_, path) in list.iter().rev().skip(15) {
            validate_writable_file(path)?;
            if path.file_stem().and_then(|v| v.to_str()) == Some(&crate::digest(path)?) {
                fs::remove_file(path)?
            }
        }
        target
    };
    Ok(json!({"path":path,"bytes":bytes.len()}))
}
