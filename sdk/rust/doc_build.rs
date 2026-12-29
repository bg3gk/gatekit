//! Render the same SDK API in a checkout and in an extracted kit.
use std::{
    fs,
    io::{self, Write},
    path::Path,
};

pub fn references(target: &Path, cargo: impl Fn(&[&str]) -> io::Result<()>) -> io::Result<()> {
    let common = [
        "doc",
        "--locked",
        "--offline",
        "--no-deps",
        "-p",
        "gatekit-sdk",
    ];
    let guest = [
        "--features",
        "gatekit-sdk/guest,gatekit-sdk/provider",
        "--target",
        "wasm32-unknown-unknown",
    ];
    for (extra, docs, module) in [
        (&[][..], "doc", ""),
        (&guest[..], "wasm32-unknown-unknown/doc", "guest/"),
    ] {
        cargo(&[&common[..], extra].concat())?;
        let root = target.join(docs).join("gatekit_sdk");
        trim_missing_impl_scripts(&root)?;
        for (wrapper, record) in [("Character", "Controlled"), ("Reaction", "ReactionOffer")] {
            let page = root.join(format!("inapi/{module}struct.{wrapper}.html"));
            let html = fs::read_to_string(&page)?;
            if let Some(updated) = record_size_link(&html, record)? {
                fs::write(page, updated)?;
            }
        }
        // Stable rustdoc links the Help and Settings logos to a directory
        // index it does not emit. Preserve an existing workspace index.
        let landing = target.join(docs).join("index.html");
        if !landing.try_exists()? {
            let mut file = fs::File::create_new(landing)?;
            file.write_all(br#"<!doctype html><title>GateKit SDK</title><a href="gatekit_sdk/index.html">GateKit SDK</a>"#)?;
        }
        let index = fs::read_to_string(root.join("index.html"))?;
        let inapi = fs::read_to_string(root.join("inapi/index.html"))?;
        if !index.contains(r#"href="inapi/index.html""#)
            || !inapi.contains(&format!(
                r#"href="{module}struct.Game.html#method.summary""#
            ))
        {
            return Err(io::Error::other(format!(
                "Missing InAPI navigation in {docs}"
            )));
        }
    }
    Ok(())
}

// Keep the SIZE bookmark on the link to the encoded record. Deref exposes
// the encoder on the wrapper, but the constant belongs to the record.
fn record_size_link(html: &str, record: &str) -> io::Result<Option<String>> {
    if html.contains(r#"id="associatedconstant.SIZE""#) {
        return Ok(None);
    }
    for prefix in ["", "../"] {
        let href = format!(r#"href="{prefix}struct.{record}.html#associatedconstant.SIZE""#);
        if let Some((before, after)) = html.split_once(&format!("<a {href}")) {
            return Ok(Some(format!(
                r#"{before}<a id="associatedconstant.SIZE" {href}{after}"#
            )));
        }
    }
    Err(io::Error::other(format!("Missing {record}::SIZE link")))
}

// rustdoc links to optional cross-crate implementor lists even for traits
// with no published implementations. Keep every list rustdoc actually emitted.
pub fn trim_missing_impl_scripts(dir: &Path) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            trim_missing_impl_scripts(&path)?;
        } else if entry.file_name().to_string_lossy().starts_with("trait.")
            && path.extension().is_some_and(|s| s == "html")
        {
            let html = fs::read_to_string(&path)?;
            for part in html.split(r#"<script src=""#).skip(1) {
                let Some((src, _)) = part.split_once(r#"" async></script>"#) else {
                    continue;
                };
                if !src.contains('"')
                    && src.contains("/trait.impl/")
                    && !dir.join(src).try_exists()?
                {
                    fs::write(
                        &path,
                        html.replace(&format!(r#"<script src="{src}" async></script>"#), ""),
                    )?;
                    break;
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_bookmark_points_to_the_record_once() {
        let html = r#"<a href="../struct.Controlled.html#associatedconstant.SIZE">Self::SIZE</a>"#;
        let page = record_size_link(html, "Controlled").unwrap().unwrap();
        assert_eq!(
            page,
            html.replace("<a ", r#"<a id="associatedconstant.SIZE" "#)
        );
        assert!(record_size_link(&page, "Controlled").unwrap().is_none());
        assert!(record_size_link(html, "ReactionOffer").is_err());
    }
}
