use sha2::{Digest, Sha256};
use std::{fs, io, path::Path};

fn hash_tree(dir: &Path, hash: &mut Sha256) -> io::Result<()> {
    let mut paths = fs::read_dir(dir)?
        .map(|e| e.map(|e| e.path()))
        .collect::<io::Result<Vec<_>>>()?;
    paths.sort();
    for path in paths {
        if path.is_dir() {
            hash_tree(&path, hash)?;
        } else if path.extension().is_some_and(|s| s == "rs") {
            hash.update(Sha256::digest(fs::read(path)?));
        }
    }
    Ok(())
}

fn main() -> io::Result<()> {
    println!("cargo:rerun-if-changed=src/portraits");
    let mut hash = Sha256::new();
    hash_tree(Path::new("src/portraits"), &mut hash)?;
    println!("cargo:rustc-env=PORTRAIT_RENDERER={:x}", hash.finalize());
    Ok(())
}
