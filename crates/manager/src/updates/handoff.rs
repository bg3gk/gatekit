//! The synchronous publisher owns release files. A detached worker bridges
//! Manager exit and publication. Startup only retires abandoned copies and
//! never runs staged code or attempts another installation.
use super::{Job, MANAGER, Temporary, atomic, catalog, game, player, profiles, release};
use release::UpdateOwner;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    env,
    fs::{self, File},
    io::{self, Read, Write},
    os::windows::{fs::OpenOptionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use windows_sys::Win32::{
    Storage::FileSystem::{
        DELETE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_SHARE_READ,
    },
    System::Threading::CREATE_NO_WINDOW,
};

const RECEIPT: &str = "gatekit-update.json";
const WORKER: &str = "apply.exe";
const RESULT: &str = "update-result.json";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    directory: PathBuf,
    owner: UpdateOwner,
    inventory: String,
    helper: String,
    archive: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Report {
    directory: PathBuf,
    worker: UpdateOwner,
    cleanup: UpdateOwner,
    result: serde_json::Value,
}

pub(super) fn report(root: &Path) -> io::Result<Option<serde_json::Value>> {
    let temp = root.join("Temp");
    if !temp.try_exists()? {
        return Ok(None);
    }
    let _pins = player::hold_route(&temp)?;
    let raw = match catalog::read_settings(&temp.join(RESULT), 256 << 10) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    let report: Report = serde_json::from_str(&raw)?;
    if report.directory != root || serde_json::to_string(&report)? != raw {
        return Err(io::Error::other("Unrecognized Manager update report"));
    }
    Ok(Some(serde_json::to_value(&report)?))
}

fn valid_name(name: &str) -> bool {
    name.strip_prefix("update-")
        .is_some_and(|token| token.len() == 16 && token.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn pinned(path: &Path) -> io::Result<File> {
    let file = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    game::validate_private_handle(&file, path)?;
    Ok(file)
}

fn claim(path: &Path) -> io::Result<File> {
    let file = File::options()
        .access_mode(FILE_GENERIC_READ | DELETE)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    game::validate_private_handle(&file, path)?;
    Ok(file)
}

fn read(stage: &Path) -> io::Result<(Request, File)> {
    let mut handle = claim(&stage.join(RECEIPT))?;
    if handle.metadata()?.len() > 64 << 10 {
        return Err(io::Error::other("Oversized update handoff"));
    }
    let mut bytes = Vec::new();
    handle.read_to_end(&mut bytes)?;
    let value: Request = serde_json::from_slice(&bytes)?;
    if value.directory != stage
        || serde_json::to_vec(&value)? != bytes
        || [&value.helper, &value.archive, &value.inventory]
            .iter()
            .any(|hash| hash.len() != 64 || !hash.bytes().all(|c| c.is_ascii_hexdigit()))
    {
        return Err(io::Error::other("Invalid update handoff"));
    }
    Ok((value, handle))
}

fn detached(path: &Path) -> Command {
    let mut cmd = Command::new(path);
    cmd.creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

fn copy(input: &mut File, path: &Path, job: &Job) -> io::Result<Temporary> {
    let size = input.metadata()?.len();
    Temporary::stage(path, |output| {
        let mut copied = 0;
        while copied < size {
            let bytes = io::copy(&mut Read::by_ref(input).take(4 << 20), output)?;
            if bytes == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "Incomplete update file",
                ));
            }
            copied += bytes;
            job.step(format!("Staging update {copied}/{size} bytes"))?;
        }
        Ok(())
    })
}

pub(super) fn schedule(root: &Path, source: &Path, job: &Job) -> io::Result<UpdateOwner> {
    let _root = player::hold_route(root)?;
    report(root)?;
    let cli = root.join("gatekit.exe");
    let inventory = root.join("gatekit-release.json");
    let _inventory = pinned(&inventory)?;
    let mut helper = pinned(&cli)?;
    let mut input = pinned(source)?;
    let hash = game::digest(&cli)?;
    if !super::read(&inventory)?["files"]["gatekit.exe"]
        .as_str()
        .is_some_and(|expected| expected.eq_ignore_ascii_case(&hash))
    {
        return Err(io::Error::other(
            "Manager CLI differs from the release inventory",
        ));
    }
    let stage =
        player::directory(root, "Temp")?.join(format!("update-{:016x}", catalog::random()?));
    let request = Request {
        directory: stage.clone(),
        owner: UpdateOwner::current()?,
        inventory: game::digest(&inventory)?,
        helper: hash,
        archive: game::digest(source)?,
    };
    fs::create_dir(&stage)?;
    let pins = player::hold_route(&stage)?;
    let child = (|| {
        let mut receipt = Temporary::stage(&stage.join(RECEIPT), |file| {
            file.write_all(&serde_json::to_vec(&request)?)
        })?;
        let worker = stage.join(WORKER);
        let zip = stage.join(MANAGER);
        let archive = copy(&mut input, &zip, job)?;
        let image = copy(&mut helper, &worker, job)?;
        if game::digest(&worker)? != request.helper || game::digest(&zip)? != request.archive {
            return Err(io::Error::other("Staged update changed before dispatch"));
        }
        // After dispatch only the verified helper can report publication.
        job.step("Handing off Manager update")?;
        drop(receipt.reader.take());
        let child = detached(&worker)
            .args(["__replace", &request.owner.to_string(), &request.archive])
            .current_dir(&stage)
            .spawn()?;
        receipt.handoff();
        archive.handoff();
        image.handoff();
        Ok::<_, io::Error>(child)
    })();
    drop(pins);
    if child.is_err() {
        let _ = fs::remove_dir(&stage);
    }
    UpdateOwner::child(&child?)
}

pub fn replace(owner: &str, hash: &str) -> io::Result<()> {
    let worker = game::profile::resolve(&env::current_exe()?)?;
    let stage = worker.parent().unwrap();
    let name = stage
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| valid_name(n));
    if name.is_none()
        || !stage.parent().is_some_and(|d| d.ends_with("Temp"))
        || worker != stage.join(WORKER)
    {
        return Err(io::Error::other("Unexpected update staging location"));
    }
    let root = stage.parent().and_then(Path::parent).unwrap();
    let _pins = player::hold_route(stage)?;
    let (request, _receipt) = read(stage)?;
    if request.owner != owner.parse::<UpdateOwner>()?
        || request.archive != hash
        || game::digest(&worker)? != request.helper
    {
        return Err(io::Error::other("Unexpected update owner or payload"));
    }
    let result = (|| {
        request.owner.wait()?;
        let zip = stage.join(MANAGER);
        let _zip = pinned(&zip)?;
        if game::digest(&zip)? != request.archive {
            return Err(io::Error::other("Staged update changed"));
        }
        release::replace_manager(root, &zip, &request.inventory)
    })();
    let outcome = match &result {
        Ok(value) => value.clone(),
        Err(e) => json!({"error":e.to_string()}),
    };
    let launcher = root.join("gatekit.exe");
    let _cli = pinned(&launcher)?;
    let inventory = super::read(&root.join("gatekit-release.json"))?;
    let actual = game::digest(&launcher)?;
    if !inventory["files"]["gatekit.exe"]
        .as_str()
        .is_some_and(|hash| hash.eq_ignore_ascii_case(&actual))
    {
        return Err(io::Error::other("Updated launcher changed"));
    }
    let owner = UpdateOwner::current()?;
    let cleanup = detached(&launcher)
        .args(["__retire-update", &owner.to_string(), name.unwrap(), hash])
        .current_dir(root)
        .spawn()?;
    report(root)?;
    let report = Report {
        directory: root.to_owned(),
        worker: owner,
        cleanup: UpdateOwner::child(&cleanup)?,
        result: outcome,
    };
    atomic(
        &root.join("Temp").join(RESULT),
        &serde_json::to_vec(&report)?,
    )?;
    result.map(drop)
}

fn discard(stage: &Path, request: Request, receipt: File) -> io::Result<()> {
    let mut claims = Vec::new();
    for (name, hash) in [(WORKER, request.helper), (MANAGER, request.archive)] {
        claims.extend(release::checked_revision(&stage.join(name), Some(&hash))?);
    }
    for file in claims {
        profiles::remove_artifact(file)?;
    }
    profiles::remove_artifact(receipt)?;
    Ok(())
}

pub fn retire(owner: &str, name: &str, hash: &str) -> io::Result<()> {
    if !valid_name(name) {
        return Err(io::Error::other("Invalid update directory"));
    }
    owner.parse::<UpdateOwner>()?.wait()?;
    let root = game::profile::resolve(env::current_exe()?.parent().unwrap())?;
    let stage = root.join("Temp").join(name);
    let pins = player::hold_route(&stage)?;
    let (request, receipt) = read(&stage)?;
    if request.archive != hash {
        return Err(io::Error::other("Unexpected update receipt"));
    }
    discard(&stage, request, receipt)?;
    drop(pins);
    fs::remove_dir(stage)
}

pub(super) fn recover(root: &Path) -> io::Result<()> {
    let temp = root.join("Temp");
    if !temp.try_exists()? {
        return Ok(());
    }
    let _pins = player::hold_route(&temp)?;
    for entry in fs::read_dir(temp)? {
        let entry = entry?;
        if !entry.file_name().to_str().is_some_and(valid_name) || !entry.file_type()?.is_dir() {
            continue;
        }
        let stage = entry.path();
        let Ok(route) = player::hold_route(&stage) else {
            continue;
        };
        let Ok((request, receipt)) = read(&stage) else {
            continue;
        };
        if !matches!(request.owner.active(), Ok(false)) {
            continue;
        }
        if discard(&stage, request, receipt).is_ok() {
            drop(route);
            let _ = fs::remove_dir(stage);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_during_copy_or_before_dispatch_retires_only_owned_files() -> io::Result<()> {
        let parent = game::profile::resolve(env::current_exe()?.parent().unwrap())?;
        let root = parent.join(game::profile::unique()?);
        fs::create_dir(&root)?;
        let helper = root.join("gatekit.exe");
        let source = root.join("local.zip");
        let inventory = root.join("gatekit-release.json");
        let temp = root.join("Temp");
        fs::write(&helper, b"inert fixture")?;
        fs::write(&source, vec![123; (4 << 20) + 1])?;
        let digest = game::digest(&source)?;
        fs::write(
            &inventory,
            serde_json::to_vec(&json!({"files":{"gatekit.exe":game::digest(&helper)?}}))?,
        )?;
        for boundary in ["Staging update 4194304/", "Handing off Manager update"] {
            let cancel = crate::Cancellation::default();
            let job = Job {
                send: &|label| {
                    if label.starts_with(boundary) {
                        cancel.cancel();
                    }
                },
                cancelled: &cancel,
            };
            let error = schedule(&root, &source, &job).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::Interrupted, "{error}");
            assert_eq!(game::digest(&source)?, digest);
            assert_eq!(fs::read(&helper)?, b"inert fixture");
            assert!(fs::read_dir(&temp)?.next().is_none());
        }
        fs::remove_dir(temp)?;
        for path in [helper, source, inventory] {
            fs::remove_file(path)?;
        }
        fs::remove_dir(root)
    }

    #[test]
    fn update_reports_round_trip_the_publishers_result_order() -> io::Result<()> {
        let root = game::profile::resolve(&env::temp_dir())?.join(game::profile::unique()?);
        let temp = root.join("Temp");
        fs::create_dir_all(&temp)?;
        let file = temp.join(RESULT);
        let path = serde_json::to_string(&root)?;
        let owner = serde_json::to_string(&UpdateOwner::current()?)?;
        let receipt = |result: &str| {
            format!(
                r#"{{"directory":{path},"worker":{owner},"cleanup":{owner},"result":{result}}}"#
            )
        };
        for result in [
            r#"{"version":"2.0.0","changed":5}"#,
            r#"{"changed":5,"version":"2.0.0"}"#,
        ] {
            fs::write(&file, receipt(result))?;
            let value = report(&root)?.unwrap();
            assert_eq!(value["result"]["changed"], 5);
            assert_eq!(value["result"]["version"], "2.0.0");
        }
        fs::write(&file, receipt(r#"{"changed":5,"changed":0}"#))?;
        assert!(report(&root).is_err());
        fs::remove_file(file)?;
        fs::remove_dir(temp)?;
        fs::remove_dir(root)
    }

    #[test]
    fn a_stale_handoff_requires_its_original_directory_and_closed_payloads() -> io::Result<()> {
        let root = game::profile::resolve(&env::temp_dir())?.join(game::profile::unique()?);
        let temp = root.join("Temp");
        let stage = temp.join("update-0123456789abcdef");
        fs::create_dir_all(&stage)?;
        let marker = stage.join(RECEIPT);
        let helper = stage.join(WORKER);
        let archive = stage.join(MANAGER);
        fs::write(&helper, b"helper")?;
        fs::write(&archive, b"archive")?;
        let mut request = Request {
            directory: stage.clone(),
            owner: UpdateOwner::current()?,
            inventory: "a".repeat(64),
            helper: game::digest(&helper)?,
            archive: game::digest(&archive)?,
        };
        fs::write(&marker, serde_json::to_vec(&request)?)?;
        recover(&root)?;
        assert!(helper.exists() && archive.exists());
        let mut old = json!(request.owner);
        old["created"] = json!(old["created"].as_u64().unwrap() - 1);
        request.owner = serde_json::from_value(old)?;
        request.directory = root.join("Other");
        fs::write(&marker, serde_json::to_vec(&request)?)?;
        recover(&root)?;
        assert!(helper.exists() && archive.exists());
        request.directory = stage.clone();
        fs::write(&marker, serde_json::to_vec(&request)?)?;
        let active = claim(&marker)?;
        recover(&root)?;
        assert!(helper.exists() && archive.exists());
        drop(active);
        let active = File::options().write(true).open(&archive)?;
        recover(&root)?;
        assert!(helper.exists() && archive.exists());
        drop(active);
        fs::write(&archive, b"foreign")?;
        recover(&root)?;
        assert_eq!(fs::read(&archive)?, b"foreign");
        assert!(helper.exists() && marker.exists());
        fs::write(&archive, b"archive")?;
        // Simulate losing power after the first checked unlink.
        fs::remove_file(&helper)?;
        recover(&root)?;
        assert!(!stage.exists());
        fs::remove_dir(&temp)?;
        fs::remove_dir(root)
    }
}
