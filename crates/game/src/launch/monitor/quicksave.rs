//! Regression fixtures for quicksave completion, archive bounds and writers.
use super::*;
use crate::{checked, fail, profile};
use sha2::{Digest, Sha256};
use std::{
    io::{Seek, SeekFrom},
    os::windows::fs::OpenOptionsExt,
};
use windows_sys::Win32::{
    Foundation::ERROR_SHARING_VIOLATION,
    Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
    },
};

const STORY: &str = "PlayerProfiles/Public/Savegames/Story";

// Keep each directory entry fixed during traversal without blocking game writes.
fn hold(dir: &Path) -> io::Result<File> {
    let file = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(dir)?;
    if !checked(dir)?.is_dir() {
        return Err(fail("Unexpected test directory"));
    }
    Ok(file)
}

fn saves(dir: &Path) -> io::Result<Option<PathBuf>> {
    let _pin = hold(dir)?;
    let mut save = None;
    for item in fs::read_dir(dir)? {
        let path = item?.path();
        let found = if checked(&path)?.is_dir() {
            saves(&path)?
        } else if path
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("lsv"))
        {
            Some(path)
        } else {
            None
        };
        if let Some(path) = found
            && save.replace(path).is_some()
        {
            return Err(fail("Multiple saves in the test profile"));
        }
    }
    Ok(save)
}

fn fresh(player: &Path) -> io::Result<()> {
    let story = player.join(STORY);
    if profile::resolve(&story)? != story
        || saves(player)?.is_some()
        || fs::read_dir(story)?.next().is_some()
    {
        return Err(fail("Quicksave requires an empty private test profile"));
    }
    Ok(())
}

fn quick_slot(story: &Path, file: &Path) -> bool {
    let Some(slot) = file
        .parent()
        .filter(|d| d.parent() == Some(story))
        .and_then(Path::file_name)
        .and_then(|s| s.to_str())
    else {
        return false;
    };
    let Some(stem) = file.file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    let valid = stem
        .strip_prefix("QuickSave_")
        .or_else(|| stem.strip_prefix("QuickSave "))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()));
    valid && slot.rsplit_once("__").is_some_and(|(_, name)| name == stem)
}

// A v18 single-part LSPK ends with its compressed file list. A header alone,
// a truncated body or an unfinished index cannot qualify as a completed save.
fn directory_count(mut file: impl Read + Seek) -> io::Result<u32> {
    let size = file.seek(SeekFrom::End(0))?;
    file.rewind()?;
    let mut header = [0u8; 40];
    file.read_exact(&mut header)?;
    let offset = u64::from_le_bytes(header[8..16].try_into().unwrap());
    let length = u32::from_le_bytes(header[16..20].try_into().unwrap());
    if &header[..8] != b"LSPK\x12\0\0\0"
        || header[38..] != [1, 0]
        || offset <= 40
        || length <= 8
        || offset.checked_add(u64::from(length)) != Some(size)
    {
        return Err(fail("Invalid or incomplete LSPK v18 quicksave"));
    }
    file.seek(SeekFrom::Start(offset))?;
    let mut list = [0u8; 8];
    file.read_exact(&mut list)?;
    let count = u32::from_le_bytes(list[..4].try_into().unwrap());
    if count < 2 || u32::from_le_bytes(list[4..].try_into().unwrap()) != length - 8 {
        return Err(fail("Incomplete quicksave directory"));
    }
    Ok(count)
}

fn observe(player: &Path) -> io::Result<Option<serde_json::Value>> {
    let story = player.join(STORY);
    let Some(path) = saves(&story)? else {
        return Ok(None);
    };
    if !quick_slot(&story, &path) || profile::resolve(&path)? != path {
        return Err(fail("Unexpected save slot after F5"));
    }
    let _slot = hold(path.parent().unwrap())?;
    // No write/delete sharing. A writer still finishing this file is retried,
    // never interrupted or inferred to be finished after an arbitrary delay.
    let mut file = match crate::profile_shot::pin(&path, false) {
        Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) => return Ok(None),
        result => result?,
    };
    crate::validate_private_handle(&file, &path)?;
    let entries = directory_count(&mut file)?;
    file.rewind()?;
    let mut hash = Sha256::new();
    let bytes = io::copy(&mut file, &mut hash)?;
    if saves(player)?.as_ref() != Some(&path) || bytes != file.metadata()?.len() {
        return Err(fail("Quicksave identity changed"));
    }
    Ok(Some(
        json!({"archive":path.strip_prefix(player).map_err(io::Error::other)?,
        "bytes":bytes,"sha256":format!("{:x}",hash.finalize()),"lspk_version":18,"entries":entries}),
    ))
}

impl Log {
    fn completed_quicksave(
        &self,
        opts: &Options,
        player: &Path,
    ) -> io::Result<Option<serde_json::Value>> {
        if !self.progress.save_cycle.complete() || !self.progress.ready(opts) {
            return Ok(None);
        }
        observe(player)
    }

    fn poll_test_log(&mut self) -> io::Result<()> {
        let mut names = String::new();
        self.append_log_paths(&mut names)?;
        let mut logs = names.lines().filter_map(|s| s.strip_prefix("network_log="));
        let Some(name) = logs.next() else {
            return if self.file.is_some() {
                Err(fail("Test log disappeared"))
            } else {
                Ok(())
            };
        };
        if logs.next().is_some() {
            return Err(fail("Multiple new test logs"));
        }
        if self.file.is_none() {
            let path = self.bin.join(name);
            let file = File::options()
                .read(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(&path)?;
            crate::validate_private_handle(&file, &path)?;
            self.file = Some(file);
        }
        self.poll()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    // Synthetic envelope with the same v18 header and index bounds as the QA
    // archives. No profile, save payload or game installation is required.
    fn envelope() -> Vec<u8> {
        let mut archive = vec![0; 72];
        archive[..8].copy_from_slice(b"LSPK\x12\0\0\0");
        archive[8] = 48;
        archive[16] = 24;
        archive[38] = 1;
        archive[48] = 6;
        archive[52] = 16;
        archive
    }

    #[test]
    fn rejects_partial_or_ambiguous_archives() -> io::Result<()> {
        let archive = envelope();
        assert_eq!(directory_count(Cursor::new(&archive))?, 6);
        for size in 0..archive.len() {
            assert!(directory_count(Cursor::new(&archive[..size])).is_err());
        }
        for (index, value) in [
            (0, 0),
            (4, 17),
            (15, 255),
            (16, 0),
            (38, 2),
            (48, 1),
            (52, 15),
        ] {
            let mut changed = archive.clone();
            changed[index] = value;
            assert!(directory_count(Cursor::new(&changed)).is_err());
        }
        let story = Path::new("Story");
        for slot in [
            "Tav__QuickSave_0/QuickSave_0.lsv",
            "Tav__QuickSave 1/QuickSave 1.lsv",
        ] {
            assert!(quick_slot(story, &story.join(slot)));
        }
        for slot in [
            "QuickSave_0.lsv",
            "Tav__QuickSave_0/QuickSave_1.lsv",
            "Tav__AutoSave_0/AutoSave_0.lsv",
        ] {
            assert!(!quick_slot(story, &story.join(slot)));
        }
        Ok(())
    }

    #[test]
    fn closed_archive_waits_for_actual_client_and_server_save_cycles() -> io::Result<()> {
        use std::io::Write;
        let parent = profile::resolve(std::env::current_exe()?.parent().unwrap())?;
        let root = parent.join(format!("gatekit-log-{}", profile::unique()?));
        fs::create_dir(&root)?;
        let bin = root.join("Game/bin");
        let slot = root.join(STORY).join("Tav__QuickSave_0");
        fs::create_dir_all(&bin)?;
        fs::create_dir_all(&slot)?;
        let mut log = Log::before(&root)?;
        let mut network = File::create_new(bin.join("network.2026-12-16T21-45-19-962211.log"))?;
        let opts = Options {
            level: Some("GustavX:Basic_Level_A".into()),
            inactive: true,
            ..Default::default()
        };
        writeln!(
            network,
            "ServerLoadProtocol: Load mod and level request: GustavX, Basic_Level_A"
        )?;
        writeln!(
            network,
            "ServerLoadProtocol: Received level loaded (Basic_Level_A) from 1"
        )?;
        writeln!(network, "SERVER STATE SWAP - from: Sync, to: Running")?;
        writeln!(
            network,
            "CLIENT STATE SWAP - from: PrepareRunning, to: Running"
        )?;
        log.poll_test_log()?;
        assert!(log.progress.ready(&opts));

        // The writer closed the LSV before either Save transition reached the monitor.
        let save = slot.join("QuickSave_0.lsv");
        fs::write(&save, envelope())?;
        assert!(log.completed_quicksave(&opts, &root)?.is_none());
        writeln!(network, "esv::GameStateQueued: Save")?;
        writeln!(network, "SERVER STATE SWAP - from: Running, to: Save")?;
        writeln!(network, "CLIENT STATE SWAP - from: Running, to: Save")?;
        writeln!(network, "SERVER STATE SWAP - from: Save, to: Running")?;
        writeln!(network, "ecl::GameStateQueued: Running")?;
        log.poll_test_log()?;
        assert!(log.completed_quicksave(&opts, &root)?.is_none());
        assert!(!log.progress.saved);
        writeln!(network, "CLIENT STATE SWAP - from: Save, to: Running")?;
        log.poll_test_log()?;
        assert!(std::mem::take(&mut log.progress.saved));
        let session = root.join("test");
        notify_save(&session)?;
        notify_save(&session)?;
        assert_eq!(fs::metadata(session.with_extension("saved"))?.len(), 0);
        fs::write(session.with_extension("saved"), "foreign")?;
        assert!(notify_save(&session).is_err());
        assert!(log.completed_quicksave(&opts, &root)?.is_some());
        fs::remove_file(&save)?;
        assert!(log.completed_quicksave(&opts, &root)?.is_none());

        // A previous cycle or a missing server entry must not authorize close.
        log.progress.save_cycle = Cycle::default();
        fs::write(save, envelope())?;
        writeln!(network, "CLIENT STATE SWAP - from: Running, to: Save")?;
        writeln!(network, "CLIENT STATE SWAP - from: Save, to: Running")?;
        writeln!(network, "SERVER STATE SWAP - from: Save, to: Running")?;
        log.poll_test_log()?;
        assert!(log.progress.ready(&opts));
        assert!(log.completed_quicksave(&opts, &root)?.is_none());
        assert!(!log.progress.saved);
        drop(network);
        drop(log);
        crate::validate_tree(&root, true)?;
        fs::remove_dir_all(root)
    }

    #[test]
    fn only_one_unlinked_closed_save_in_a_fresh_tree() -> io::Result<()> {
        let parent = profile::resolve(std::env::current_exe()?.parent().unwrap())?;
        let root = parent.join(format!("gatekit-log-{}", profile::unique()?));
        fs::create_dir(&root)?;
        let story = root.join(STORY);
        fs::create_dir_all(&story)?;
        fresh(&root)?;
        let prior = root.join("old.LSV");
        fs::write(&prior, b"preserve")?;
        assert!(fresh(&root).is_err());
        fs::remove_file(prior)?;
        let link = root.join("alias");
        junction::create(&story, &link)?;
        let refused = fresh(&root).is_err();
        junction::delete(&link)?;
        fs::remove_dir(&link)?;
        assert!(refused);
        let slot = story.join("Tav__QuickSave_0");
        fs::create_dir(&slot)?;
        assert!(fresh(&root).is_err());
        let save = slot.join("QuickSave_0.lsv");
        fs::write(&save, envelope())?;
        let writer = File::options().append(true).open(&save)?;
        assert!(observe(&root)?.is_none());
        drop(writer);
        assert_eq!(observe(&root)?.unwrap()["entries"], 6);
        fs::hard_link(&save, &link)?;
        let refused = observe(&root).is_err();
        fs::remove_file(&link)?;
        assert!(refused);
        fs::write(slot.join("second.lsv"), envelope())?;
        assert!(observe(&root).is_err());
        let bin = root.join("Game/bin");
        fs::create_dir_all(&bin)?;
        let old = bin.join("network.2026-12-16T20-46-44-1.log");
        fs::write(
            &old,
            "CLIENT STATE SWAP - from: PrepareRunning, to: Running\n",
        )?;
        let mut log = Log::before(&root)?;
        log.poll_test_log()?;
        assert!(log.progress.phase.is_empty());
        fs::write(
            bin.join("network.2026-12-16T20-46-44-2.log"),
            "CLIENT STATE SWAP - from: PrepareRunning, to: Running\n",
        )?;
        log.poll_test_log()?;
        assert_eq!(log.progress.phase, "Running");
        fs::write(bin.join("network.2026-12-16T20-46-44-3.log"), b"another")?;
        assert!(log.poll_test_log().is_err());
        drop(log);
        crate::validate_tree(&root, true)?;
        fs::remove_dir_all(root)
    }
}
