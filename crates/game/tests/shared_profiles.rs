use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

const PRIVATE: [&str; 5] = [
    "Home/AppData/Local/Larian Studios/Baldur's Gate 3/Mods",
    "Home/AppData/Local/Larian Studios/Baldur's Gate 3/PlayerProfiles/Public/Savegames/Story",
    "GateKit",
    "Temp",
    "Sessions",
];

fn probe(path: &Path) -> io::Result<fs::File> {
    let root = gatekit_game::profile::resolve(path)?;
    gatekit_game::profile::verify(&root)?;
    let lock = gatekit_game::profile::lock(&root)?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let name = format!("{stamp}-{}.probe", std::process::id());
    for relative in PRIVATE {
        fs::File::create_new(root.join(relative).join(&name))?.write_all(name.as_bytes())?;
    }
    Ok(lock)
}

#[test]
#[ignore = "Private worker for the process lifetime test"]
fn hold_profile() -> io::Result<()> {
    let Some(path) = std::env::var_os("GATEKIT_PROBE_PROFILE") else {
        return Ok(()); // Also allow a blanket --include-ignored test run.
    };
    let _lock = probe(Path::new(&path))?;
    println!("Profile locked");
    io::stdout().flush()?;
    io::stdin().read_line(&mut String::new())?;
    Ok(())
}

fn wait_probe(profile: &Path) -> io::Result<Child> {
    let mut child = Command::new(std::env::current_exe()?)
        .args(["--ignored", "--exact", "hold_profile", "--nocapture"])
        .env("GATEKIT_PROBE_PROFILE", profile)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    while !line.contains("Profile locked") {
        assert!(reader.read_line(&mut line)? > 0, "{line}");
    }
    child.stdout = Some(reader.into_inner());
    Ok(child)
}

#[test]
fn shared_images_with_independent_process_lifetimes() -> io::Result<()> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::current_exe()?
        .with_file_name(format!("gatekit-shared-{}-{stamp}", std::process::id()));
    fs::create_dir(&root)?;
    let source = root.join("installation");
    fs::create_dir_all(source.join("bin"))?;
    fs::write(source.join("bin/bg3.exe"), b"inert Vulkan build")?;
    fs::write(source.join("bin/bg3_dx11.exe"), b"inert DX11 build")?;
    let a = root.join("A");
    let b = root.join("B");
    for profile in [&a, &b] {
        gatekit_game::profile::create(&source, profile)?;
        assert!(!profile.join("game").exists());
    }
    assert_eq!(
        fs::read(a.join("shared-install.txt"))?,
        fs::read(b.join("shared-install.txt"))?
    );
    for occupied in [&a, &source.join("nested"), &b.join("../A/nested")] {
        assert!(gatekit_game::profile::create(&source, occupied).is_err());
    }
    let mut first = wait_probe(&a)?;
    let mut second = wait_probe(&b)?;
    assert_ne!(first.id(), second.id());
    assert_eq!(probe(&a).unwrap_err().kind(), io::ErrorKind::WouldBlock);
    first.kill()?;
    first.wait()?;
    assert!(second.try_wait()?.is_none());
    drop(probe(&a)?);
    second.stdin.take().unwrap().write_all(b"exit\n")?;
    assert!(second.wait()?.success());
    for private in PRIVATE {
        let files_a: Vec<_> = fs::read_dir(a.join(private))?.collect::<Result<_, _>>()?;
        assert_eq!(files_a.len(), 2);
        assert_eq!(fs::read_dir(b.join(private))?.count(), 1);
        for file in files_a {
            assert!(!b.join(private).join(file.file_name()).exists());
        }
    }
    fs::remove_dir_all(&a)?;
    drop(probe(&b)?);
    fs::write(source.join("bin/bg3.exe"), b"new inert image")?;
    assert!(probe(&b).is_err());
    fs::remove_dir_all(root)
}
