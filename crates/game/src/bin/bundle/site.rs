//! Assemble a Pages tree without stale rustdoc pages or Cargo artifacts.
use super::{docs, profile, validate_tree};
use std::{fs, io, path::Path};

pub(super) fn build(root: &Path, out: &Path) -> io::Result<()> {
    let out = std::path::absolute(out)?;
    if out.try_exists()? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("Choose a new site directory: {}", out.display()),
        ));
    }
    // Build on the destination volume so the complete tree moves in one rename.
    let parent = profile::resolve(
        out.parent()
            .ok_or_else(|| io::Error::other("Missing site parent directory"))?,
    )?;
    let target = parent.join(format!("GateKit-site-{}", profile::unique()?));
    fs::create_dir(&target)?;
    let result = (|| {
        docs::build(root, &target, true)?;
        let site = target.join("public");
        assemble(root, &target, &site)?;
        fs::rename(site, &out)
    })();
    validate_tree(&target, false)?;
    fs::remove_dir_all(target)?;
    result?;
    println!("Site: {}", out.join("index.html").display());
    Ok(())
}

fn assemble(root: &Path, target: &Path, site: &Path) -> io::Result<()> {
    fs::create_dir(site)?;
    fs::write(site.join(".nojekyll"), [])?;
    for input in [
        "site/index.html",
        "site/site.css",
        "site/sky.svg",
        "assets/brand/logo-round.png",
    ] {
        let path = root.join(input);
        fs::copy(&path, site.join(path.file_name().unwrap()))?;
    }
    for path in ["LICENSE", "THIRD_PARTY.md"] {
        fs::rename(target.join(path), site.join(path))?;
    }
    let docs = site.join("docs");
    fs::create_dir(&docs)?;
    fs::write(
        docs.join("index.html"),
        r#"<!doctype html><meta charset="utf-8"><title>GateKit guides and API</title>
<meta http-equiv="refresh" content="0;url=doc/gatekit_guides/index.html">
<a href="doc/gatekit_guides/index.html">GateKit guides and API</a>"#,
    )?;
    for path in ["inapi.json", "doc", "wasm32-unknown-unknown/doc"] {
        let dest = docs.join(path);
        fs::create_dir_all(dest.parent().unwrap())?;
        fs::rename(target.join(path), &dest)?;
        if path.ends_with("doc") && dest.join(".lock").try_exists()? {
            fs::remove_file(dest.join(".lock"))?;
        }
    }
    Ok(())
}

#[test]
fn site_keeps_both_references_and_excludes_build_inputs() -> io::Result<()> {
    let temp = std::env::temp_dir().join(format!("site-{}", profile::unique()?));
    fs::create_dir(&temp)?;
    let root = temp.canonicalize()?;
    let target = root.join("target");
    let site = root.join("public");
    for path in [
        "site/index.html",
        "site/site.css",
        "site/sky.svg",
        "assets/brand/logo-round.png",
        "LICENSE",
        "site/draft.md",
        "target/doc/gatekit_guides/index.html",
        "target/inapi.json",
        "target/doc/index.html",
        "target/doc/.lock",
        "target/wasm32-unknown-unknown/doc/index.html",
        "target/wasm32-unknown-unknown/doc/.lock",
        "target/wasm32-unknown-unknown/debug/build.log",
        "target/debug/build.log",
    ] {
        let file = root.join(path);
        fs::create_dir_all(file.parent().unwrap())?;
        fs::write(file, path)?;
    }
    fs::write(
        root.join("THIRD_PARTY.md"),
        "# Title\n## Documentation\nExample\n## Tools\nUnrelated",
    )?;
    for dir in [
        "doc/static.files",
        "wasm32-unknown-unknown/doc/static.files",
    ] {
        let files = target.join(dir);
        fs::create_dir(&files)?;
        fs::write(files.join("COPYRIGHT-test.txt"), "Creator")?;
        fs::write(files.join("LICENSE-test.txt"), "Shared terms")?;
    }
    docs::notices(&root, &target)?;
    assemble(&root, &target, &site)?;
    let notice = fs::read_to_string(site.join("THIRD_PARTY.md"))?;
    assert!(notice.contains("Example") && !notice.contains("Unrelated"));
    assert_eq!(notice.matches("Shared terms").count(), 1);
    assert_eq!(fs::read_dir(&site)?.count(), 8);
    let docs = site.join("docs");
    assert!(docs.join("inapi.json").is_file());
    assert!(docs.join("doc/gatekit_guides/index.html").is_file());
    assert!(fs::read_to_string(docs.join("index.html"))?.contains("doc/gatekit_guides/index.html"));
    assert_eq!(
        fs::read_dir(docs.join("wasm32-unknown-unknown"))?.count(),
        1
    );
    for path in ["doc", "wasm32-unknown-unknown/doc"] {
        assert_eq!(
            fs::read_dir(docs.join(path))?.count(),
            if path == "doc" { 3 } else { 2 }
        );
        assert_eq!(
            fs::read_to_string(docs.join(path).join("index.html"))?,
            format!("target/{path}/index.html")
        );
    }
    assert!(site.join(".nojekyll").is_file());
    assert_eq!(
        build(&root, &site).unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(
        fs::read_to_string(site.join("index.html"))?,
        "site/index.html"
    );
    validate_tree(&root, false)?;
    fs::remove_dir_all(root)
}
