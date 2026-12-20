//! Developer documents live outside the game projection, under the selected profile.
use super::*;
use gatekit_session::{hold_route, pin, publication::publish_private, validate_private_handle};
use std::{fs, path::PathBuf};

fn revision(source: &str) -> String {
    format!("{:x}", Sha256::digest(source.as_bytes()))
}

fn component(part: &str) -> bool {
    gatekit_packages::path::component(part).is_ok()
        && part
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn valid(name: &str) -> bool {
    name.len() <= 255 && name.ends_with(".rs") && name.split('/').all(component)
}

pub struct Scripts {
    root: PathBuf,
    _route: Vec<fs::File>,
}

fn read(path: &Path) -> Result<String> {
    let file = pin(path, false)?;
    validate_private_handle(&file, path)?;
    let mut source = String::new();
    file.take(16385).read_to_string(&mut source)?;
    if source.len() > 16384 {
        return Err("Script exceeds 16 KiB".into());
    }
    Ok(source)
}

impl Scripts {
    pub fn new(profile: &Path) -> Result<Self> {
        Ok(Self {
            root: profile.join("Scripts"),
            _route: hold_route(profile)?,
        })
    }

    fn folder(&self, name: &str, create: bool) -> Result<(PathBuf, Vec<fs::File>)> {
        if !valid(name) {
            return Err("Expected a relative .rs name under Scripts".into());
        }
        let mut folder = self.root.clone();
        let mut held = Vec::new();
        for part in std::iter::once("").chain(name.split('/').take(name.matches('/').count())) {
            if !part.is_empty() {
                folder.push(part)
            }
            if create {
                match fs::create_dir(&folder) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(e.into()),
                }
            }
            // NTFS rename needs write sharing on the containing directory.
            // Hold each ancestor against replacement while descending.
            held = hold_route(&folder)?;
        }
        Ok((self.root.join(name), held))
    }

    pub fn list(&self) -> Result<Value> {
        let mut files = Vec::new();
        let mut todo = vec![String::new()];
        if !self.root.try_exists()? {
            return Ok(json!({"files":files}));
        }
        let mut remaining = 4096usize;
        while let Some(prefix) = todo.pop() {
            let folder = self.root.join(&prefix);
            let _route = hold_route(&folder)?;
            for item in fs::read_dir(&folder)? {
                remaining = remaining
                    .checked_sub(1)
                    .ok_or("Too many script entries. Open by name.")?;
                let entry = item?;
                let Some(part) = entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                if !component(&part) {
                    continue;
                }
                let name = format!("{prefix}{part}");
                if name.len() > 255 {
                    continue;
                }
                let kind = entry.file_type()?;
                if kind.is_dir() {
                    todo.push(format!("{name}/"))
                } else if kind.is_file() && valid(&name) {
                    files.push(name)
                }
            }
        }
        files.sort();
        Ok(json!({"files":files}))
    }

    pub fn open(&self, name: &str) -> Result<Value> {
        let (target, _held) = self.folder(name, false)?;
        let source = read(&target)?;
        let mut result = json!({"name":name,"revision":revision(&source)});
        if source.len() > 8192 {
            result["large"] = true.into()
        } else {
            result["source"] = source.into()
        }
        Ok(result)
    }

    pub fn evaluation(&self, operation: &str, args: &str) -> Result<Value> {
        let mode = match operation {
            "preview-file" => "preview",
            "run-file" => "rust",
            _ => return Err("Unknown file operation".into()),
        };
        let (name, expected) = args.split_once(' ').ok_or("Expected NAME SHA256")?;
        let (target, _held) = self.folder(name, false)?;
        let source = read(&target)?;
        if !expected.eq_ignore_ascii_case(&revision(&source)) {
            return Err("File changed. Open it again.".into());
        }
        Ok(json!({"op":mode,"source":source}))
    }

    pub fn save(&self, args: &str) -> Result<Value> {
        let (header, source) = args.split_once('\n').ok_or("Expected a script body")?;
        let (name, expected) = header.split_once(' ').ok_or("Expected NAME REVISION")?;
        if source.len() > 8192 {
            return Err("Script exceeds the editor limit".into());
        }
        let new = expected == "-";
        let (target, _held) = self.folder(name, new)?;
        // One writer per destination. Stage complete bytes before the revision
        // check, then publish with a single same-directory rename.
        let stage = format!("editor-{}.tmp", revision(&name.to_lowercase()));
        publish_private(&target, Some(&stage), source.as_bytes(), !new, || {
            if !new
                && !expected
                    .eq_ignore_ascii_case(&revision(&read(&target).map_err(io::Error::other)?))
            {
                return Err(io::Error::other("File changed. Draft retained."));
            }
            Ok(())
        })?;
        Ok(json!({"name":name,"revision":revision(source)}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires packaged cells and the pinned Rust wasm32 target"]
    fn linked_script_previews_the_last_expression_without_changing_session_state() -> Result<()> {
        let root = std::env::current_exe()?
            .with_file_name(format!("script-wasm-test-{}", std::process::id()));
        fs::create_dir(&root)?;
        let scripts = Scripts::new(&root)?;
        let folder = root.join("Scripts");
        fs::create_dir(&folder)?;
        let path = folder.join("counter.rs");
        let source = format!("count += 2;\n{}\ncount * 3", " ".repeat(8192));
        fs::write(&path, &source)?;
        let reference = format!("counter.rs {}", revision(&source));
        let observation = json!({"epoch":1,"sequence":0,"events":[]});
        let mut console = Console::default();
        let mut evaluate = |request: Value| -> Result<Value> {
            let reply = console.submit(&root, &request, observation.clone(), Default::default())?;
            assert!(reply["error"].is_null(), "{reply}");
            Ok(reply["value"].clone())
        };
        evaluate(json!({"op":"rust","source":"let mut count: i64 = 1;"}))?;
        assert_eq!(
            evaluate(scripts.evaluation("preview-file", &reference)?)?,
            9
        );
        assert_eq!(evaluate(json!({"op":"preview","source":"count"}))?, 1);
        assert_eq!(evaluate(scripts.evaluation("run-file", &reference)?)?, 9);
        assert_eq!(evaluate(json!({"op":"preview","source":"count"}))?, 3);
        drop(console);
        drop(scripts);
        fs::remove_file(path)?;
        fs::remove_dir(folder)?;
        fs::remove_dir(root)?;
        Ok(())
    }

    #[test]
    fn preview_reads_the_complete_revision_without_committing_it() -> Result<()> {
        let root = std::env::current_exe()?
            .with_file_name(format!("script-preview-test-{}", std::process::id()));
        fs::create_dir(&root)?;
        let scripts = Scripts::new(&root)?;
        let folder = root.join("Scripts");
        fs::create_dir(&folder)?;
        let name = "status.rs";
        let path = folder.join(name);
        let observation = json!({"epoch":41,"sequence":2,"events":[]});
        let mut console = Console::default();
        let history = json!({"op":"rust","source":":history"});
        console.submit(
            &root,
            &json!({"op":"rust","source":"obs"}),
            observation.clone(),
            Default::default(),
        )?;
        let before = console.submit(&root, &history, observation.clone(), Default::default())?;
        let op = "preview-file";
        let ticket = json!({"op":op,"ticket":23});
        let panel = |result| -> Result<Value> {
            let answer = panel_answer(&ticket, result);
            assert_eq!(answer["ticket"], 23);
            let text: Value = serde_json::from_str(answer["text"].as_str().unwrap())?;
            assert_eq!(text["op"], op);
            Ok(text)
        };
        for bytes in [8193, 16384] {
            let source = format!("{:>bytes$}", "generation");
            fs::write(&path, &source)?;
            let opened = scripts.open(name)?;
            assert_eq!(opened["large"], true);
            assert!(opened.get("source").is_none());
            let args = format!("{name} {}", opened["revision"].as_str().unwrap());
            let request = scripts.evaluation(op, &args)?;
            assert_eq!(request["source"], source);
            let result =
                console.submit(&root, &request, observation.clone(), Default::default())?;
            assert_eq!(panel(Ok(result))?["value"], 41);

            fs::write(&path, format!("{:>bytes$}", "obs"))?;
            let error = panel(scripts.evaluation(op, &args))?;
            assert_eq!(error["error"], "File changed. Open it again.");
        }
        fs::write(&path, ":reset")?;
        let request = scripts.evaluation(op, &format!("{name} {}", revision(":reset")))?;
        let rejected =
            panel(console.submit(&root, &request, observation.clone(), Default::default()))?;
        assert!(rejected["error"].is_string());
        assert_eq!(
            console.submit(&root, &history, observation, Default::default())?,
            before
        );
        assert!(!console.watching());
        let oversized = "x".repeat(16385);
        fs::write(&path, &oversized)?;
        assert!(scripts.open(name).is_err());
        assert!(
            scripts
                .evaluation(op, &format!("{name} {}", revision(&oversized)))
                .is_err()
        );
        drop(console);
        drop(scripts);
        fs::remove_file(path)?;
        fs::remove_dir(folder)?;
        fs::remove_dir(root)?;
        Ok(())
    }

    #[test]
    fn revisions_preserve_drafts_and_reject_unsafe_names() -> Result<()> {
        let root =
            std::env::current_exe()?.with_file_name(format!("script-test-{}", std::process::id()));
        fs::create_dir(&root)?;
        let scripts = Scripts::new(&root)?;
        assert_eq!(scripts.list()?["files"], json!([]));
        for name in [
            "../a.rs",
            "C:/a.rs",
            "dir//a.rs",
            "CON.rs",
            "a./b.rs",
            "x:stream.rs",
            "dir\\a.rs",
            "COM¹.rs",
        ] {
            assert!(scripts.save(&format!("{name} -\nx")).is_err());
        }
        let name = "kit/щит.rs";
        let original = "let x=4;\r\nx+5\n  ";
        let saved = scripts.save(&format!("{name} -\n{original}"))?;
        let hash = saved["revision"].as_str().unwrap();
        assert_eq!(scripts.open(name)?["source"], original);
        assert_eq!(scripts.list()?["files"], json!([name]));
        assert!(scripts.save(&format!("{name} -\n42")).is_err());
        assert_eq!(
            scripts.evaluation("run-file", &format!("{name} {hash}"))?,
            json!({"op":"rust","source":original})
        );
        scripts.save(&format!("{name} {hash}\n42"))?;
        assert!(scripts.save(&format!("{name} {hash}\n55")).is_err());
        assert!(
            scripts
                .evaluation("run-file", &format!("{name} {hash}"))
                .is_err()
        );
        assert_eq!(scripts.open(name)?["source"], "42");
        drop(scripts);
        fs::remove_file(root.join("Scripts").join(name))?;
        fs::remove_dir(root.join("Scripts/kit"))?;
        fs::remove_dir(root.join("Scripts"))?;
        fs::remove_dir(root)?;
        Ok(())
    }
}
