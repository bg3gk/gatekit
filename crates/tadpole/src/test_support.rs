//! Only compiled into tests: deletion is restricted to their unique, explicitly owned temp roots.
pub fn scratch() -> std::path::PathBuf {
    let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap();
    let dir = std::env::var_os("CARGO_TARGET_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| workspace.join("target"))
        .join("manager-tmp");
    std::fs::create_dir_all(&dir).expect("workspace test directory");
    dir
}

pub fn remove_owned_temp(path: &std::path::Path) {
    let root = std::fs::canonicalize(path).expect("owned test directory exists");
    let parent = std::fs::canonicalize(scratch()).expect("temporary root exists");
    assert!(
        root.parent() == Some(parent.as_path())
            && root
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("tadpole-")),
        "refusing recursive cleanup outside owned Tadpole temporary directory: {}",
        root.display()
    );
    std::fs::remove_dir_all(root).expect("remove owned test directory");
}
