//! Compare an operator observation and private capture with any recorded review.
use gatekit_live_provider::recording::{self, field as value};
use gatekit_live_provider::review::{Reviews, frame::FRAME};
use sha2::{Digest, Sha256};
use std::{
    env,
    error::Error,
    fs,
    io::{self, Read},
    os::windows::fs::OpenOptionsExt,
    path::Path,
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn component(name: &str) -> Result<()> {
    if Path::new(name).file_name().and_then(|n| n.to_str()) != Some(name) || name.contains(':') {
        return Err("Expected a profile-local filename".into());
    }
    Ok(())
}

fn hash(path: &Path) -> Result<String> {
    let mut hash = Sha256::new();
    io::copy(&mut fs::File::open(path)?, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

/// Accept the exact uncompressed 32-bit DIB emitted by the window readback.
fn capture_hash(path: &Path) -> Result<String> {
    // Match the producer's immutable capture: a writer or replacement in
    // progress must finish before this verifier can observe the image.
    let mut file = fs::File::options().read(true).share_mode(1).open(path)?;
    let mut header = [0u8; 54];
    file.read_exact(&mut header)?;
    let word = |i| u32::from_le_bytes(header[i..i + 4].try_into().unwrap());
    let width = word(18);
    let height = word(22);
    let expected = width
        .checked_mul(height)
        .and_then(|n| n.checked_mul(4))
        .and_then(|n| n.checked_add(54));
    if &header[..2] != b"BM"
        || word(10) != 54
        || word(14) != 40
        || !(1..=8192).contains(&width)
        || !(1..=8192).contains(&height)
        || word(26) != 0x0020_0001
        || word(30) != 0
        || expected != Some(word(2))
        || file.metadata()?.len() != u64::from(word(2))
    {
        return Err("Invalid private window capture format or length".into());
    }
    let mut digest = Sha256::new();
    digest.update(header);
    io::copy(&mut file, &mut digest)?;
    Ok(format!("{:x}", digest.finalize()))
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    let [profile, session, filename, observation] = args.as_slice() else {
        return Err("Expected PROFILE SESSION_ID PRIVATE_BMP_FILENAME REVIEWED_OBSERVATION".into());
    };
    component(session)?;
    component(filename)?;
    if observation.trim().is_empty()
        || observation.len() > 2048
        || observation.chars().any(char::is_control)
    {
        return Err("Expected a short single-line visual observation".into());
    }
    let root = recording::view(Path::new(profile))?;
    let record = recording::session_file(&root, session, "game")?;
    let renderer = value(&record, "renderer")?;
    let (exe, pin_index) = match renderer {
        "dx11" => ("bg3_dx11.exe", 2),
        "vulkan" => ("bg3.exe", 3),
        _ => return Err("Unknown renderer".into()),
    };
    let pid: u32 = value(&record, "game_pid")?.parse()?;
    if pid == 0 {
        return Err("Invalid session PID".into());
    }
    let prefix = format!("window-readback-{renderer}-{pid}-");
    let (timestamp, attempt) = filename
        .strip_prefix(&prefix)
        .and_then(|s| s.strip_suffix(".bmp"))
        .and_then(|s| s.split_once('-'))
        .ok_or("Capture filename disagrees with session")?;
    let time: u128 = timestamp.parse()?;
    let _: u32 = attempt.parse()?;
    if time < value(&record, "started_unix_ns")?.parse()? {
        return Err("Capture predates game".into());
    }
    if time
        > std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    {
        return Err("Capture timestamp is in the future".into());
    }
    if recording::game_record(&root, session, time)? != record {
        return Err("Process record changed during review".into());
    }
    let build = hash(&root.join("Game/bin").join(exe))?;
    let pin = fs::read_to_string(root.join("shared-install.txt"))?;
    if pin.lines().next() != Some(gatekit_game::profile::INSTALL_MARKER)
        || pin.lines().nth(pin_index) != Some(&build)
        || build != value(&record, "executable_sha256")?
    {
        return Err("Renderer build mismatch".into());
    }
    let path = fs::canonicalize(root.join("GateKit/screenshots").join(filename))?;
    if path.parent() != Some(root.join("GateKit/screenshots").as_path()) {
        return Err("Capture outside profile".into());
    }
    let digest = capture_hash(&path)?;
    let trace = format!("frame-v1-{session}-{timestamp}-{attempt}-{digest}");
    let method = "Visual review of a private PID-scoped window readback";
    let body = format!(
        "{method}\nSession {session}\nRenderer {renderer}\nPID {pid}\nImage {build}\nCapture {digest}\nObserved {observation}"
    );
    if let Some(db) = Reviews::optional(&root)?
        && db.recorded(FRAME, &trace)?
    {
        let frame = db.reviewed_frame(&trace)?;
        if frame.session != *session
            || frame.pid != pid
            || frame.timestamp != time
            || frame.renderer != renderer
            || frame.build != build
            || frame.digest != digest
            || Path::new(&frame.source) != path
            || frame.observed != *observation
        {
            return Err("Recorded frame differs from selected observation".into());
        }
        println!("Recorded observation {trace}");
    }
    println!("{body}\nCapture key {trace}");
    Ok(())
}
