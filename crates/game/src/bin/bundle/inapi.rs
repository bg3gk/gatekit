//! Index the commands advertised by Host and the public methods rendered
//! for each SDK target. The pinned rustdoc expands macros and applies cfg.
//! Only public type pages and their method anchors are read, never rustdoc's
//! JavaScript search data or the comments in the Rust source.
use gatekit_sdk::inapi::{OPERATIONS, Operation};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::Path,
};

type Methods = BTreeMap<String, String>;

fn methods(
    target: &Path,
    link_prefix: &str,
    module: &str,
    prefix: &str,
    out: &mut Methods,
) -> io::Result<()> {
    let dir = target.join(module);
    let index = fs::read_to_string(dir.join("index.html"))?;
    // Use links from the freshly generated module. An incremental build
    // can leave obsolete files in the output directory.
    let pages: BTreeSet<_> = index
        .split("href=\"")
        .skip(1)
        .filter_map(|s| s.split_once('"').map(|(href, _)| href))
        .filter(|s| s.starts_with("struct.") || s.starts_with("enum."))
        .filter(|s| s.ends_with(".html") && !s.contains(['/', '\\', '#']))
        .collect();
    let mut missing = Vec::new();
    for page in pages {
        let ty = page.split('.').nth(1).unwrap();
        let html = fs::read_to_string(dir.join(page))?;
        // Skip methods inherited through Deref. Their own type has a page.
        let own = html.split("id=\"deref-methods-").next().unwrap();
        for section in own.split("<section id=\"method.").skip(1) {
            let Some((name, body)) = section.split_once("\" class=\"method\">") else {
                continue; // Trait implementation.
            };
            let key = format!("{prefix}{ty}::{name}");
            if !body
                .split_once("</section>")
                .is_some_and(|(_, after)| after.starts_with("</summary><div class=\"docblock\">"))
            {
                missing.push(key.clone());
            }
            let href = format!("{link_prefix}{module}/{page}#method.{name}");
            if out.insert(key.clone(), href).is_some() {
                return Err(io::Error::other(format!("Duplicate InAPI method {key}")));
            }
        }
    }
    if !missing.is_empty() {
        return Err(io::Error::other(format!(
            "Missing method documentation in {module}: {}",
            missing.join(", ")
        )));
    }
    Ok(())
}

fn commands(ops: &[Operation], native: &Methods, wasm: &Methods) -> io::Result<Vec<Value>> {
    let mut seen = BTreeSet::new();
    let mut rows = Vec::new();
    for op in ops {
        let method = format!("{}::{}", op.owner, op.native_method);
        let guest = op
            .script_method
            .map(|name| format!("guest::{}::{name}", op.owner));
        if !seen.insert(op.name)
            || !native.contains_key(&method)
            || guest.as_ref().is_some_and(|key| !wasm.contains_key(key))
            || guest.is_some() != op.script.is_some()
            || [
                op.summary,
                op.kind,
                op.platform,
                op.conditions,
                op.result,
                op.errors,
                op.example,
                op.console_example,
                op.output_type,
            ]
            .iter()
            .any(|s| s.trim().is_empty())
        {
            return Err(io::Error::other(format!(
                "Incomplete or duplicate InAPI command {} ({method}, {guest:?})",
                op.name
            )));
        }
        rows.push(json!({
            "name": op.name, "summary": op.summary, "kind": op.kind,
            "parameters": op.parameters, "output_type": op.output_type,
            "native": method, "guest": guest, "console_example": op.console_example
        }));
    }
    Ok(rows)
}

/// Links resolve from the SDK guide in the kit or the Cargo target directory in a checkout.
pub(super) fn catalog(target: &Path, link_prefix: &str) -> io::Result<Vec<u8>> {
    let mut native = Methods::new();
    let mut wasm = Methods::new();
    methods(
        target,
        link_prefix,
        "doc/gatekit_sdk/inapi",
        "",
        &mut native,
    )?;
    let module = "wasm32-unknown-unknown/doc/gatekit_sdk/inapi";
    methods(target, link_prefix, module, "", &mut wasm)?;
    methods(
        target,
        link_prefix,
        &format!("{module}/guest"),
        "guest::",
        &mut wasm,
    )?;
    let operations = commands(OPERATIONS, &native, &wasm)?;
    Ok(serde_json::to_vec(&json!({
        "operations": operations, "methods": {"native": native, "wasm": wasm}
    }))?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gatekit_game::{profile, validate_tree};
    use gatekit_sdk::inapi::CONTROLLED;
    use std::{
        env,
        io::Write,
        process::{Command, Stdio},
    };

    #[test]
    fn index_follows_public_rustdoc_and_reports_missing_docs() -> io::Result<()> {
        let exe = env::current_exe()?;
        let scratch = exe.with_file_name(format!("InAPI-doc-{}", profile::unique()?));
        fs::create_dir(&scratch)?;
        let result = check_fixture(&scratch);
        validate_tree(&scratch, false)?;
        fs::remove_dir_all(scratch)?;
        result
    }

    fn check_fixture(scratch: &Path) -> io::Result<()> {
        let mut child = Command::new("rustdoc")
            .args(["--edition=2024", "--crate-name", "fixture", "-", "-o"])
            .arg(scratch)
            .stdin(Stdio::piped())
            .spawn()?;
        child.stdin.take().unwrap().write_all(
            br#"
            #[derive(Clone)]
            pub struct Compass;
            impl Compass {
                /// Read the current direction.
                pub fn direction(&self) -> u8 { 0 }
                #[doc(hidden)]
                pub fn internal(&self) {}
            }
            impl std::ops::Deref for Compass {
                type Target = str;
                fn deref(&self) -> &str { "N" }
            }
            pub mod incomplete {
                pub struct Compass;
                impl Compass { pub fn direction(&self) -> u8 { 0 } }
            }
        "#,
        )?;
        assert!(child.wait()?.success());
        let mut native = Methods::new();
        methods(scratch, "../target/", "fixture", "", &mut native)?;
        assert_eq!(native.len(), 1);
        assert_eq!(
            native["Compass::direction"],
            "../target/fixture/struct.Compass.html#method.direction"
        );
        let op = Operation {
            owner: "Compass",
            native_method: "direction",
            name: "inapi.direction",
            summary: "Read the current direction.",
            output_type: "u8",
            script_method: None,
            script: None,
            ..CONTROLLED
        };
        let wasm = Methods::new();
        let rows = commands(&[op], &native, &wasm)?;
        assert_eq!(rows[0]["native"], "Compass::direction");
        assert_eq!(rows[0]["console_example"], op.console_example);
        assert!(rows[0]["guest"].is_null());
        assert!(commands(&[op, op], &native, &wasm).is_err());
        assert!(commands(&[Operation { errors: "", ..op }], &native, &wasm).is_err());
        assert!(commands(&[CONTROLLED], &native, &wasm).is_err());
        let err = methods(scratch, "", "fixture/incomplete", "", &mut Methods::new()).unwrap_err();
        assert!(err.to_string().contains("Compass::direction"));
        Ok(())
    }
}
