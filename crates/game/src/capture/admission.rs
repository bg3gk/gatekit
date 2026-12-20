//! All publishers for one launch compete for the same three ranges
//! beyond the end of the immutable game receipt. Acquiring a permit
//! neither extends the file nor prevents normal receipt reads.
use super::*;
use std::os::windows::io::AsRawHandle;
use windows_sys::Win32::{
    Foundation::ERROR_LOCK_VIOLATION,
    Storage::FileSystem::{
        LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx, UnlockFileEx,
    },
    System::IO::OVERLAPPED,
};

pub(super) struct Capacity {
    receipt: PathBuf,
}

pub(super) struct Permit {
    file: File,
    index: u32,
}

fn at(index: u32) -> OVERLAPPED {
    let mut pos = OVERLAPPED::default();
    pos.Anonymous.Anonymous.Offset = 65536 + index;
    pos
}

impl Drop for Permit {
    fn drop(&mut self) {
        // Closing this unshared handle also releases its byte range on
        // interruption, including an exit before the worker's destructor.
        unsafe {
            UnlockFileEx(self.file.as_raw_handle(), 0, 1, 0, &mut at(self.index));
        }
    }
}

impl Capacity {
    pub(super) fn new(root: &Path, session: &str) -> Self {
        Self {
            receipt: root.join("Sessions").join(format!("{session}.game")),
        }
    }
    pub(super) fn reserve(&self, recording: bool) -> io::Result<Permit> {
        // Service::start holds a verified Window. Keep the parent pinned
        // until we have opened and checked the individual receipt handle.
        let _sessions = pin(self.receipt.parent().unwrap(), true)?;
        let file = pin(&self.receipt, false)?;
        crate::validate_private_handle(&file, &self.receipt)?;
        if file.metadata()?.len() > 16384 {
            return Err(io::Error::other("Oversized session record"));
        }
        let range = if recording { 2..3 } else { 0..2 };
        for index in range {
            let locked = unsafe {
                LockFileEx(
                    file.as_raw_handle(),
                    LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
                    0,
                    1,
                    0,
                    &mut at(index),
                )
            };
            if locked != 0 {
                return Ok(Permit { file, index });
            }
            let e = io::Error::last_os_error();
            if e.raw_os_error() != Some(ERROR_LOCK_VIOLATION as i32) {
                return Err(e);
            }
        }
        Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "Capture publication queue full",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Read},
        os::windows::io::AsHandle,
        process::{Command, Stdio},
    };

    const SESSION: &str = "gatekit-run-42-1";
    const RECEIPT: &[u8] = b"renderer=vulkan\nrecord_complete=true\n";

    fn initialize(path: &Path) -> io::Result<Capacity> {
        fs::create_dir_all(path.join("Sessions"))?;
        let c = Capacity::new(path, SESSION);
        fs::write(&c.receipt, RECEIPT)?;
        Ok(c)
    }

    #[test]
    fn recording_never_claims_still_capacity() -> io::Result<()> {
        super::super::tests::fixture(|root| {
            let a = initialize(&root.join("first"))?;
            let b = initialize(&root.join("second"))?;
            let record = a.reserve(true)?;
            let still = a.reserve(false)?;
            let second = a.reserve(false)?;
            assert_eq!(
                a.reserve(true).err().unwrap().kind(),
                io::ErrorKind::WouldBlock
            );
            assert_eq!(
                a.reserve(false).err().unwrap().kind(),
                io::ErrorKind::WouldBlock
            );
            let other = b.reserve(true)?;
            assert_eq!(fs::read(&a.receipt)?, RECEIPT);
            drop(record);
            drop(a.reserve(true)?);
            drop((second, still, other));
            drop(a.reserve(false)?);
            assert_eq!(fs::read(&a.receipt)?, RECEIPT);
            Ok(())
        })
    }

    #[test]
    fn interrupted_publisher_releases_session_capacity() -> io::Result<()> {
        const CHILD: &str = "GATEKIT_CAPTURE_ADMISSION_FIXTURE";
        if let Some(root) = std::env::var_os(CHILD) {
            let root = PathBuf::from(root).canonicalize()?;
            let parent = std::env::current_exe()?.parent().unwrap().canonicalize()?;
            if root.parent() != Some(parent.as_path())
                || !root
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("gatekit-capture-")
            {
                return Err(io::Error::other("Invalid capture fixture"));
            }
            let _held = crate::player::hold_route(&root)?;
            let c = Capacity::new(&root, SESSION);
            let _permit = c.reserve(true)?;
            return publish(&root.join("pending.gif"), |file| {
                file.write_all(b"GIF89a")?;
                file.sync_all()?;
                let mut out = io::stdout().lock();
                writeln!(out, "PERMIT-HELD")?;
                out.flush()?;
                io::stdin().read_exact(&mut [0u8])?;
                // Interrupt an encoder after a durable partial write. Neither
                // Permit::drop nor the publication callback completes.
                std::process::exit(0);
            });
        }
        super::super::tests::fixture(|root| {
            let c = initialize(root)?;
            let mut child = Command::new(std::env::current_exe()?)
                .args([
                    "--exact",
                    "capture::admission::tests::interrupted_publisher_releases_session_capacity",
                    "--nocapture",
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .env(CHILD, root)
                .spawn()?;
            let window = Window {
                target: crate::profile_shot::tests::inert_window(
                    child.id(),
                    &child.as_handle().try_clone_to_owned()?,
                )?,
                desktop: None,
                root: root.to_owned(),
            };
            let mut out = BufReader::new(child.stdout.take().unwrap());
            let held = out
                .by_ref()
                .lines()
                .any(|s| s.is_ok_and(|line| line.contains("PERMIT-HELD")));
            let blocked = c.reserve(true).err().map(|e| e.kind());
            let still = c.reserve(false);
            let path = root.join("pending.gif");
            let absent = matches!(fs::symlink_metadata(&path), Err(e) if e.kind() == io::ErrorKind::NotFound);
            let live = window.ensure_live();
            let _ = child.stdin.take().unwrap().write_all(&[1]);
            let status = child.wait()?;
            assert!(status.success() && held);
            live?;
            assert!(window.ensure_live().is_err());
            assert!(absent && !path.try_exists()?);
            publish_bytes(&path, b"complete")?;
            assert!(publish_bytes(&path, b"replacement").is_err());
            assert_eq!(fs::read(&path)?, b"complete");
            assert_eq!(blocked, Some(io::ErrorKind::WouldBlock));
            drop(still?);
            drop(c.reserve(true)?);
            assert_eq!(fs::read(&c.receipt)?, RECEIPT);
            Ok(())
        })
    }
}
