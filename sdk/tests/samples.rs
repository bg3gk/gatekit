use std::{
    fs,
    path::{Path, PathBuf},
    sync::OnceLock,
};

// Host fixtures pin packages through the end of the test process. Keep one
// immutable, input-addressed staging tree beside each Cargo test binary.
pub fn examples() -> &'static Path {
    static DIRECTORY: OnceLock<PathBuf> = OnceLock::new();
    DIRECTORY.get_or_init(|| {
        let parent = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .canonicalize()
            .unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../sdk/examples");
        let temp = parent.join(format!(
            "staging-{}",
            gatekit_game::profile::unique().unwrap()
        ));
        fs::create_dir(&temp).unwrap();
        let mut hashes = Vec::new();
        for name in ["data", "resources", "overrides", "translation"] {
            let index =
                gatekit_game::project::author::stage(&source.join(name), &temp.join(name), None)
                    .unwrap();
            hashes.push((name, index.build));
        }
        let hash = gatekit_session::packages::source::Source::folder(&temp)
            .unwrap()
            .inventory()
            .unwrap()
            .digest();
        let path = parent.join(format!("sdk-{hash}"));
        if !path.try_exists().unwrap() {
            let result = gatekit_session::publication::move_new(&temp, &path);
            if !path.try_exists().unwrap() {
                result.unwrap()
            }
        }
        if temp.try_exists().unwrap() {
            gatekit_game::validate_tree(&temp, true).unwrap();
            fs::remove_dir_all(temp).unwrap();
        }
        for (name, hash) in hashes {
            let pkg = gatekit_game::packages::verify(&path.join(name)).unwrap();
            assert_eq!(pkg.sha256, hash);
        }
        path
    })
}
