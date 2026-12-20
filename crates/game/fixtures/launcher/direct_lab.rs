//! Direct-launch experiment for Windows x64. All executables are copies of this lab.
use std::env;
use std::ffi::c_void;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::process::{self, Child, Command, Stdio};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetProcessTimes(
        process: *mut c_void,
        creation: *mut u64,
        exit: *mut u64,
        kernel: *mut u64,
        user: *mut u64,
    ) -> i32;
}

fn created(child: &Child) -> io::Result<u64> {
    let [mut start, mut exit, mut kernel, mut user] = [0u64; 4];
    // The child owns this live HANDLE. Each FILETIME occupies eight bytes.
    let ok = unsafe {
        GetProcessTimes(
            child.as_raw_handle(),
            &mut start,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(start)
    }
}

fn main() -> io::Result<()> {
    if env::args().nth(1).as_deref() == Some("silent-test-child") {
        println!("{}", process::id());
        println!("{}", env::current_exe()?.canonicalize()?.display());
        io::stdout().flush()?;
        return io::stdin().read_exact(&mut [0]);
    }

    let program = env::current_exe()?;
    let root = program.parent().unwrap();
    let renderers = ["FixtureDX11.exe", "FixtureVulkan.exe"];
    for install in ["A", "B"] {
        let bin = root.join(install).join("bin");
        std::fs::create_dir(root.join(install))?;
        std::fs::create_dir(&bin)?;
        for image in renderers {
            std::fs::copy(&program, bin.join(image))?;
        }
    }

    // Start B first, then three A processes including a second A/DX11.
    let mut runs = vec![];
    for (install, index) in [("B", 0), ("A", 0), ("A", 1), ("A", 0), ("B", 1)] {
        let path = root.join(install).join("bin").join(renderers[index]);
        let child = Command::new(&path)
            .current_dir(path.parent().unwrap())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .arg("silent-test-child")
            .spawn()?;
        let stamp = created(&child)?;
        runs.push((install, index, path, child, stamp));
    }
    for (install, index, path, child, stamp) in &mut runs {
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let id = lines.next().unwrap()?.parse::<u32>().unwrap();
        let observed = lines.next().unwrap()?;
        assert_eq!(id, child.id());
        assert_eq!(Path::new(&observed), path.canonicalize()?);
        assert_eq!(created(child)?, *stamp);
        assert!(child.try_wait()?.is_none());
        println!("{install} {} {id} {stamp}", renderers[*index]);
    }
    for (_, _, _, mut child, _) in runs {
        child.stdin.take().unwrap().write_all(&[1])?;
        assert!(child.wait()?.success());
    }
    Ok(())
}
