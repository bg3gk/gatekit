use super::*;
use crate::{content::tests::pack, resources::catalog::Query};
use gatekit_packages::archive::Directory;
use std::fs;

const TEX: &str = "Generated/Public/Game/Assets/Cone.DDS";
const MOVIE: &str = "Video/Intro.bk2";
fn input(path: PathBuf, id: &str) -> Input {
    Input {
        path,
        provider: id.into(),
        variant: String::new(),
    }
}

#[test]
fn mixed_archives_only_emit_winning_ranges_and_follow_order() -> io::Result<()> {
    let root = std::env::temp_dir()
        .canonicalize()?
        .join(crate::profile::unique()?);
    fs::create_dir(&root)?;
    let a = input(root.join("one.pak"), "local/first");
    let b = input(root.join("two.gkm"), "author/second");
    let pak = pack(&[
        (TEX, b"stock"),
        (MOVIE, b"old"),
        ("Public/Mod/data.xml", b"unique"),
    ]);
    fs::write(&a.path, &pak)?;
    let mut zip = vec![];
    let entries = [(TEX, &b"grid"[..]), (MOVIE, &b"new"[..])];
    let members = entries.map(|(name, bytes)| projection::Member {
        name,
        game_path: Some(name),
        data: Data::Bytes(bytes),
    });
    projection::write(&mut zip, &members, 2, 100)?;
    fs::write(&b.path, &zip)?;
    let index = Index {
        package: b.provider.clone(),
        files: entries
            .iter()
            .map(|(name, data)| gatekit_packages::resources::File {
                member: name.to_string(),
                role: "native".into(),
                path: Some(name.to_string()),
                length: data.len() as u64,
                digest: format!("{:x}", Sha256::digest(data)),
            })
            .collect(),
        ..Default::default()
    };
    let mut inputs = vec![a.clone(), b.clone()];
    let mut last = None;
    for (iteration, body, movie) in [(0, &b"grid"[..], b"new"), (1, &b"stock"[..], b"old")] {
        let mut plan = Plan::open(&inputs, std::slice::from_ref(&index))?;
        assert_eq!(plan.conflicts.len(), 2);
        let key = plan.key()?;
        assert_ne!(key, last);
        last = key;
        assert!(File::options().write(true).open(&inputs[1].path).is_err());
        let page = Catalog::open(None, &inputs, vec![index.clone()])?.query(&Query {
            path: Some(TEX.into()),
            ..Default::default()
        })?;
        assert_eq!(page["rows"][0]["direct"]["winner"], inputs[1].provider);
        let output = root.join(format!("output{iteration}.pak"));
        plan.write(&mut File::create_new(&output)?)?;
        let dir = Directory::open(&output)?;
        assert_eq!(dir.priority(), 255);
        assert_eq!(fs::read(&output)?[20], 2);
        assert_eq!(dir.len(), 2);
        assert_eq!(dir.member(0), Some((TEX, Some(body.len() as u64))));
        assert_eq!(dir.range(0, 0, body.len())?, body);
        assert_eq!(dir.range(1, 0, 3)?, movie);
        inputs.reverse();
    }
    assert_eq!(fs::read(a.path)?, pak);
    assert_eq!(fs::read(b.path)?, zip);
    crate::validate_tree(&root, true)?;
    fs::remove_dir_all(root)
}

#[test]
fn ambiguous_and_unavailable_paths_do_not_publish() -> io::Result<()> {
    let root = std::env::temp_dir()
        .canonicalize()?
        .join(crate::profile::unique()?);
    fs::create_dir(&root)?;
    let inputs = [
        input(root.join("one.pak"), "local/a"),
        input(root.join("two.pak"), "local/b"),
    ];
    fs::write(&inputs[0].path, pack(&[(TEX, b"1")]))?;
    for (name, priority, reason) in [
        (TEX, 255, "priority"),
        (&TEX.to_lowercase(), 100, "spelling"),
    ] {
        let mut pak = pack(&[(name, b"2")]);
        pak[21] = priority;
        fs::write(&inputs[1].path, pak)?;
        let mut plan = Plan::open(&inputs, &[])?;
        assert!(plan.key().unwrap_err().to_string().contains(reason));
    }
    fs::write(&inputs[1].path, pack(&[(TEX, b"2"), (TEX, b"3")]))?;
    assert!(Plan::open(&inputs, &[])?.validate().is_err());
    fs::write(
        &inputs[1].path,
        pack(&[("Generated/Public/Game/Unique.DDS", b"3")]),
    )?;
    assert!(Plan::open(&inputs, &[])?.key()?.is_none());
    crate::validate_tree(&root, true)?;
    fs::remove_dir_all(root)
}
