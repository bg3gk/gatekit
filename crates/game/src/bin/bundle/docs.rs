//! Build the shared handbook in the native rustdoc tree.
use super::notices::{Appendix, section};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Write},
    path::Path,
    process::Command,
};

const LIBS: &[&str] = &[
    "manager",
    "game",
    "packages",
    "host",
    "session",
    "media",
    "overlay",
    "capture",
    "i18n",
    "binary",
    "tadpole",
    "candlekeep",
    "vulkan-canary",
];
const WASM: &str = "wasm32-unknown-unknown/doc";
const REPOSITORY: &str = "https://github.com/bg3gk/gatekit";

pub(super) fn build(root: &Path, target: &Path, site: bool) -> io::Result<()> {
    let packages: Vec<_> = LIBS.iter().map(|name| format!("gatekit-{name}")).collect();
    let mut args = vec!["doc", "--locked", "--offline", "--no-deps", "--lib"];
    for name in &packages {
        args.extend(["-p", name]);
    }
    super::cargo(root, target, &args)?;
    let catalog = super::inapi_catalog(root, target, "")?;
    fs::write(target.join("inapi.json"), &catalog)?;
    let api: serde_json::Value = serde_json::from_slice(&catalog)?;
    let method = |platform: &str, name: &str| {
        api["methods"][platform][name]
            .as_str()
            .ok_or_else(|| io::Error::other(format!("Missing {platform} {name}")))
    };
    let native = method("native", "Party::controlled")?;
    let wasm = method("wasm", "guest::Party::controlled")?;
    let mut index = include_str!("index.md.in")
        .replace("@native", native)
        .replace("@wasm", wasm)
        .replace(
            "@watch_native",
            method("native", "Character::watch_health")?,
        )
        .replace(
            "@watch_wasm",
            method("wasm", "guest::Character::watch_health")?,
        );
    let title = index
        .find('\n')
        .ok_or_else(|| io::Error::other("Missing guide index title"))?;
    let home = if site {
        "[GateKit home](../../../index.html) · "
    } else {
        ""
    };
    index.insert_str(
        title,
        &format!("\n\n{home}[GateKit on GitHub]({REPOSITORY})"),
    );
    for name in LIBS {
        let lib = name.replace(|c: char| !c.is_ascii_alphanumeric(), "_");
        index.push_str(&format!("\n- [{name}](../gatekit_{lib}/index.html)"));
    }
    render(root, target, &index, native, wasm, site)?;
    for (dir, back) in [
        ("doc", "../gatekit_guides/"),
        (WASM, "../../../doc/gatekit_guides/"),
    ] {
        let docs = target.join(dir);

        fs::write(
            docs.join("index.html"),
            format!(
                r#"<!doctype html><title>GateKit</title><a href="{back}index.html">GateKit guides and API</a>"#,
                back = &back[3..]
            ),
        )?;
        for name in std::iter::once("sdk").chain(LIBS.iter().copied().filter(|_| dir == "doc")) {
            let page = docs.join(format!("gatekit_{}/index.html", name.replace('-', "_")));
            if name != "sdk" {
                super::doc_build::trim_missing_impl_scripts(page.parent().unwrap())?;
            }
            let body = fs::read_to_string(&page)?;
            let link = format!(
                r#"<a href="{back}index.html">GateKit guides and API</a> · <a href="{REPOSITORY}">GateKit on GitHub</a>"#
            );
            if !body.contains(&link) {
                let (before, after) = body.split_once("<main>").ok_or_else(|| {
                    io::Error::other(format!("Missing rustdoc main in {}", page.display()))
                })?;
                fs::write(page, format!("{before}<main>{link}{after}"))?;
            }
        }
    }

    notices(root, target)
}

pub(super) fn notices(root: &Path, target: &Path) -> io::Result<()> {
    let mut appendix = Appendix::default();
    for dir in [
        "doc/static.files",
        "wasm32-unknown-unknown/doc/static.files",
    ] {
        let mut files = BTreeMap::new();
        for entry in fs::read_dir(target.join(dir))? {
            let entry = entry?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| io::Error::other("Invalid rustdoc asset name"))?;
            if name.starts_with("COPYRIGHT-") || name.contains("LICENSE-") {
                files.insert(name, fs::read_to_string(entry.path())?);
            }
        }
        if !files.keys().any(|name| name.starts_with("COPYRIGHT-"))
            || !files.keys().any(|name| name.contains("LICENSE-"))
        {
            return Err(io::Error::other(format!(
                "Missing rustdoc notices in {dir}"
            )));
        }
        for (name, text) in files {
            appendix.add(&format!("{dir}/{name}"), &text)?;
        }
    }
    let source = fs::read_to_string(root.join("THIRD_PARTY.md"))?;
    fs::copy(root.join("LICENSE"), target.join("LICENSE"))?;
    fs::write(
        target.join("THIRD_PARTY.md"),
        appendix.finish(format!(
            "# GateKit documentation dependencies\n\n{}\n",
            section(&source, "Documentation")?
        )),
    )
}

fn module(path: &Path) -> String {
    let parent = path.parent().unwrap();
    let stem = path.file_stem().unwrap().to_str().unwrap();
    match stem {
        "README" if parent.as_os_str().is_empty() => "gatekit".into(),
        "README" | "SKILL" => parent.file_name().unwrap().to_str().unwrap().to_owned(),
        "UI" if parent != Path::new("sdk") => {
            format!("{}_ui", parent.file_name().unwrap().to_string_lossy())
        }
        "runtime" if parent != Path::new("design") => "runtime_notes".into(),
        _ => stem.to_owned(),
    }
    .to_ascii_lowercase()
    .replace('-', "_")
}

fn render(
    root: &Path,
    target: &Path,
    index: &str,
    native: &str,
    wasm: &str,
    site: bool,
) -> io::Result<()> {
    let out = target.join("doc/gatekit_guides");
    let input = target.join("gatekit_guides.rs");
    let mut source = format!("#![doc(html_no_source)]\n#![doc = {index:?}]\n");
    let mut copied = BTreeSet::new();
    let mut pages = BTreeMap::from([(Path::new("index.md").to_owned(), String::new())]);
    // Follow rustdoc's actual links one level at a time. Rebuild the same
    // crate so its sidebar and search index include every reachable guide.
    loop {
        fs::File::create_new(&input)?.write_all(source.as_bytes())?;
        let status = Command::new("rustdoc")
            .current_dir(root)
            .args(["--edition=2024", "-Dwarnings", "-o"])
            .arg(target.join("doc"))
            .arg(&input)
            .status();
        fs::remove_file(&input)?;
        if !status?.success() {
            return Err(io::Error::other("rustdoc failed on gatekit_guides"));
        }
        let mut pending = BTreeSet::new();
        for (path, name) in &pages {
            let page = out.join(name).join("index.html");
            let prefix = if name.is_empty() { "" } else { "../" };
            let html = fs::read_to_string(&page)?;
            let mut parts = html.split("<a href=\"");
            let mut rendered = parts.next().unwrap().to_owned();
            for part in parts {
                rendered.push_str("<a href=\"");
                let (href, tail) = part.split_once('"').unwrap();
                let (file, anchor) = href.split_at(href.find('#').unwrap_or(href.len()));
                if file.is_empty()
                    || file.contains("://")
                    || file.ends_with(".html")
                    || (name.is_empty() && file == "../../inapi.json")
                {
                    rendered.push_str(part);
                    continue;
                }
                let absolute = root
                    .join(path.parent().unwrap())
                    .join(file)
                    .canonicalize()
                    .map_err(|e| io::Error::other(format!("{}: {file}: {e}", path.display())))?;
                let rel = absolute.strip_prefix(root).map_err(io::Error::other)?;
                let link = match rel.to_str().unwrap().replace('\\', "/").as_str() {
                    "LICENSE" if site => "../../../LICENSE".into(),
                    "LICENSE" => "../../LICENSE".into(),
                    "sdk/rust/inapi.rs" if name == "sdk" => format!("../../{native}"),
                    "sdk/rust/inapi/guest.rs" if name == "sdk" => format!("../../{wasm}"),
                    file if file.ends_with(".md") => {
                        if !pages.contains_key(rel) {
                            pending.insert(rel.to_owned());
                        }
                        format!("{}/index.html", module(rel))
                    }
                    file => {
                        if copied.insert(rel.to_owned()) {
                            let copy = out.join("files").join(rel);
                            fs::create_dir_all(copy.parent().unwrap())?;
                            fs::copy(&absolute, copy)?;
                        }
                        format!("files/{file}")
                    }
                };
                rendered.push_str(&format!("{prefix}{link}{anchor}\"{tail}"));
            }
            fs::write(page, rendered)?;
        }
        if pending.is_empty() {
            println!(
                "{} guides: {}",
                pages.len(),
                out.join("index.html").display()
            );
            return Ok(());
        }
        for path in pending {
            let text = fs::read_to_string(root.join(&path))?;
            // Drop skill metadata and the repository banner before the title.
            let article = text
                .strip_prefix("# ")
                .or_else(|| text.split_once("\n# ").map(|(_, body)| body))
                .ok_or_else(|| io::Error::other(format!("Missing title in {}", path.display())))?;
            let (title, body) = article.split_once('\n').unwrap_or((article, ""));
            let article = format!(
                "# {title}\n\n[Architecture](../architecture/index.html) · [Native SDK](../../gatekit_sdk/index.html) · [Wasm SDK](../../../wasm32-unknown-unknown/doc/gatekit_sdk/index.html) · [GateKit on GitHub]({REPOSITORY})\n\n{body}"
            );
            let name = module(&path);
            source.push_str(&format!("#[doc = {article:?}]\npub mod {name} {{}}\n"));
            pages.insert(path, name);
        }
    }
}

#[test]
fn rendered_links_reach_nested_headings_and_leave_code_alone() -> io::Result<()> {
    let dir = std::env::temp_dir().join(format!("guide-{}", super::profile::unique()?));
    fs::create_dir(&dir)?;
    let root = dir.canonicalize()?;
    let out = root.join("doc/gatekit_guides");
    fs::create_dir(root.join("nested"))?;
    fs::write(root.join("LICENSE"), "Project license")?;
    fs::write(
        root.join("nested/README.md"),
        "---\nname: test\n---\n# A guide\n\n## Run it\n\n~~~text\n[sample](absent.md)\n~~~\n\n[More](long.md#other-1) [License](../LICENSE)\n",
    )?;
    fs::write(
        root.join("nested/long.md"),
        "# Guide\n\n## Other\n\n## Other\n\n[Back](README.md#run-it)\n",
    )?;
    render(
        &root,
        &root,
        "# Start\n\n[Run](nested/README.md#run-it)\n",
        "",
        "",
        false,
    )?;
    let index = fs::read_to_string(out.join("index.html"))?;
    let guide = fs::read_to_string(out.join("nested/index.html"))?;
    let long = fs::read_to_string(out.join("long/index.html"))?;
    assert!(index.contains(r##"href="nested/index.html#run-it""##));
    assert!(guide.contains(r#"id="run-it""#) && !guide.contains("name: test"));
    assert!(guide.contains(r##"href="../long/index.html#other-1""##));
    assert!(guide.contains("[sample](absent.md)"));
    assert!(guide.contains(&format!(r#"href="{REPOSITORY}">GateKit on GitHub</a>"#)));
    assert!(guide.contains(r#"href="../../../LICENSE""#));
    assert!(long.contains(r#"id="other-1""#));
    assert!(long.contains(r##"href="../nested/index.html#run-it""##));
    let nested = root.join("nested");
    assert!(
        render(
            &nested,
            &root,
            "# Start\n\n[Outside](../LICENSE)",
            "",
            "",
            false
        )
        .is_err()
    );
    super::validate_tree(&root, false)?;
    fs::remove_dir_all(root)
}
