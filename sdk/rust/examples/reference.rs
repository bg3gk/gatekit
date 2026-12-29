//! Build both SDK references at the paths used by sdk/inapi.json.
#[path = "../doc_build.rs"]
mod doc_build;

use std::{io, path::Path, process::Command};

fn main() -> io::Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap();
    let target = root.join("target");
    doc_build::references(&target, |args| {
        let status = Command::new(env!("CARGO"))
            .current_dir(root)
            .args(args)
            .arg("--target-dir")
            .arg(&target)
            .env("CARGO_ENCODED_RUSTDOCFLAGS", "-Dwarnings")
            .status()?;
        if status.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!("cargo doc: {status}")))
        }
    })
}
