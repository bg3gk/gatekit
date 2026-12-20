//! Private evidence paths shared by native UI review commands.
use crate::decoder::{digest, locked};
use crate::review::frame::Frame;
use std::{
    error::Error,
    fs,
    io::Read,
    path::{Path, PathBuf},
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

pub fn text(path: &Path, limit: u64) -> Result<String> {
    let mut file = locked(path)?;
    if file.metadata()?.len() > limit {
        return Err("Unexpectedly large review document".into());
    }
    let mut out = String::new();
    file.read_to_string(&mut out)?;
    Ok(out)
}

pub fn private(root: &Path, relative: &str) -> Result<PathBuf> {
    let path = root.join(relative);
    if !path.starts_with(root) || gatekit_game::profile::resolve(&path)? != path {
        return Err("Redirected private evidence path".into());
    }
    Ok(path)
}

pub fn lock_frame(root: &Path, frame: &Frame) -> Result<fs::File> {
    let shots = private(root, "GateKit/screenshots")?;
    crate::recording::frame_session(root, frame)?;
    let source = Path::new(&frame.source);
    let attempt = frame
        .key
        .rsplit('-')
        .nth(1)
        .ok_or("Missing capture attempt")?;
    let expected = format!(
        "window-readback-{}-{}-{}-{attempt}.bmp",
        frame.renderer, frame.pid, frame.timestamp
    );
    if source.canonicalize()? != source
        || source.parent() != Some(shots.as_path())
        || source.file_name().and_then(|n| n.to_str()) != Some(&expected)
    {
        return Err("Frame source differs from private capture".into());
    }
    gatekit_game::validate_writable_file(source)?;
    let handle = locked(source)?;
    if digest(&handle)? != frame.digest {
        return Err("Reviewed capture bytes have changed".into());
    }
    Ok(handle)
}
