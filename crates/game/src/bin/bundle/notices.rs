//! Map Cargo's actual build outputs to the locked registry archives.
//! Read members in memory. Never unpack upstream paths onto the filesystem.
use flate2::read::GzDecoder;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

type Files = BTreeMap<String, Vec<u8>>;
const REGISTRY: &str = "registry+https://github.com/rust-lang/crates.io-index";

#[derive(Deserialize)]
struct Lock {
    package: Vec<Pin>,
}

#[derive(Deserialize)]
struct Pin {
    name: String,
    version: String,
    source: Option<String>,
    checksum: Option<String>,
}

#[derive(Deserialize)]
struct Artifact {
    package_id: String,
    manifest_path: PathBuf,
    filenames: Vec<PathBuf>,
}

#[derive(Default)]
pub struct Artifacts(BTreeMap<String, Package>);

struct Package {
    name: String,
    version: String,
    checksum: String,
    archive: PathBuf,
    wasm_libraries: BTreeSet<String>,
    license: String,
    texts: BTreeMap<String, String>,
}

fn error_utf8(err: std::str::Utf8Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, err)
}

fn notice_text<'a>(
    name: &str,
    version: &str,
    path: &str,
    bytes: &'a [u8],
) -> io::Result<std::borrow::Cow<'a, str>> {
    // The verified rav1e archive uses Windows-1252 quotation marks in PATENTS.
    // Keep the input bytes intact and transcode only for the UTF-8 appendix.
    if (name, version, path) == ("rav1e", "0.8.1", "PATENTS") {
        let mut text = String::with_capacity(bytes.len());
        for &byte in bytes {
            text.push(match byte {
                0x93 => '“',
                0x94 => '”',
                0..=127 => char::from(byte),
                _ => return Err(error("Unexpected character in rav1e PATENTS")),
            });
        }
        return Ok(text.into());
    }
    std::str::from_utf8(bytes)
        .map(Into::into)
        .map_err(error_utf8)
}

#[test]
fn only_the_pinned_patent_notice_uses_windows_quotes() -> io::Result<()> {
    let bytes = b"\x93Control\x94\n";
    assert_eq!(
        notice_text("rav1e", "0.8.1", "PATENTS", bytes)?,
        "“Control”\n"
    );
    assert!(notice_text("rav1e", "0.8.1", "LICENSE", bytes).is_err());
    assert!(notice_text("rav1e", "0.8.1", "PATENTS", &[0xff]).is_err());
    Ok(())
}

fn error(message: impl Into<String>) -> io::Error {
    io::Error::other(message.into())
}

impl Artifacts {
    pub fn record(&mut self, workspace: &Path, target: &str, messages: &[u8]) -> io::Result<()> {
        let lock: Lock = toml::from_str(&fs::read_to_string(workspace.join("Cargo.lock"))?)
            .map_err(io::Error::other)?;
        let mut pins = BTreeMap::new();
        for pin in lock.package {
            if pin.source.as_deref() == Some(REGISTRY) {
                pins.insert(format!("{REGISTRY}#{}@{}", pin.name, pin.version), pin);
            }
        }
        let mut finished = false;
        for line in messages.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
            let msg: serde_json::Value = serde_json::from_slice(line)?;
            if msg["reason"] == "build-finished" {
                finished = msg["success"] == true;
            }
            if msg["reason"] != "compiler-artifact" {
                continue;
            }
            let artifact: Artifact = serde_json::from_value(msg)?;
            let id = artifact.package_id;
            if id.starts_with("path+") {
                // Only first-party workspace members may bypass the registry.
                let path = artifact.manifest_path.canonicalize()?;
                let root = Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../..")
                    .canonicalize()?;
                if path.starts_with(root) && id.contains("#gatekit-") {
                    continue;
                }
            }
            let pin = pins
                .get(&id)
                .ok_or_else(|| error(format!("Unrecognized Cargo source: {id}")))?;
            let checksum = pin
                .checksum
                .as_ref()
                .ok_or_else(|| error(format!("Missing checksum: {id}")))?;
            // Cargo exposes the manifest under registry/src/<index>/<crate>.
            let dir = artifact
                .manifest_path
                .ancestors()
                .nth(2)
                .ok_or_else(|| error("Missing registry index"))?;
            let cache = dir
                .ancestors()
                .nth(2)
                .ok_or_else(|| error("Missing Cargo registry"))?
                .join("cache")
                .join(
                    dir.file_name()
                        .ok_or_else(|| error("Missing registry name"))?,
                );
            let package = self.0.entry(id.clone()).or_insert_with(|| Package {
                name: pin.name.clone(),
                version: pin.version.clone(),
                checksum: checksum.clone(),
                archive: cache.join(format!("{}-{}.crate", pin.name, pin.version)),
                wasm_libraries: BTreeSet::new(),
                license: String::new(),
                texts: BTreeMap::new(),
            });
            if package.checksum != *checksum {
                return Err(error(format!("Conflicting lockfiles: {id}")));
            }
            if target == "wasm32-unknown-unknown" {
                for path in artifact.filenames {
                    if path.extension().is_some_and(|ext| ext == "rlib")
                        && path.iter().any(|part| part == target)
                    {
                        package
                            .wasm_libraries
                            .insert(path.file_name().unwrap().to_string_lossy().into_owned());
                    }
                }
            }
        }
        if !finished {
            return Err(error("Missing successful Cargo build record"));
        }
        Ok(())
    }

    pub fn collect(mut self, root: &Path, bundle: &str, extra: Files) -> io::Result<Files> {
        let folder = root.join("scripts/notices/rust");
        let supplemental: Vec<Original> =
            serde_json::from_slice(&fs::read(folder.join("index.json"))?)?;
        let excerpts: Vec<Excerpt> =
            serde_json::from_slice(&fs::read(folder.join("embedded.json"))?)?;
        let mut files = Files::new();
        if self.0.is_empty() {
            return Err(error("Empty Cargo inventory"));
        }
        for (id, package) in &mut self.0 {
            package
                .read(
                    &root.join("scripts/notices"),
                    &supplemental,
                    &excerpts,
                    &mut files,
                )
                .map_err(|e| error(format!("{id}: {e}")))?;
        }
        let mut appendix = Appendix::default();
        let mut output = overview(root, bundle, &self.0)?;
        if self.0.values().any(|p| p.name == "image") {
            output.push_str(
                "\nThis software is based in part on the work of the Independent JPEG Group.\n",
            );
        }
        for package in self.0.values() {
            writeln!(appendix.index, "\n{} {}", package.name, package.version).unwrap();
            for (path, hash) in &package.texts {
                let text = notice_text(&package.name, &package.version, path, &files[hash])
                    .map_err(|e| error(format!("{} {path}: {e}", package.name)))?;
                appendix.add(path, &text)?;
            }
            for lib in &package.wasm_libraries {
                writeln!(appendix.index, "  cells/{lib}").unwrap();
            }
        }
        if !extra.is_empty() {
            writeln!(appendix.index, "\n{bundle} components").unwrap();
        }
        for (name, bytes) in extra {
            appendix.add(&name, std::str::from_utf8(&bytes).map_err(error_utf8)?)?;
        }
        include_standard_library(&folder, &mut appendix)?;
        Ok(Files::from([(
            "THIRD_PARTY.md".into(),
            appendix.finish(output).into_bytes(),
        )]))
    }
}

pub(super) fn section<'a>(source: &'a str, name: &str) -> io::Result<&'a str> {
    source
        .split("\n## ")
        .find_map(|part| {
            let (heading, body) = part.split_once('\n')?;
            (heading.trim() == name).then_some(body.trim())
        })
        .ok_or_else(|| error(format!("Missing THIRD_PARTY section: {name}")))
}
fn overview(root: &Path, bundle: &str, packages: &BTreeMap<String, Package>) -> io::Result<String> {
    let source = fs::read_to_string(root.join("THIRD_PARTY.md"))?;
    let mut result = format!(
        "# GateKit {bundle} dependencies\n\n{}\n",
        section(&source, "Runtime")?
    );
    if bundle != "SDK" {
        writeln!(result, "\n{}", section(&source, bundle)?).unwrap();
    }
    result
        .push_str("\n## Cargo packages\n\nIncluding build dependencies and procedural macros.\n\n");
    let rows = section(&source, "Cargo packages")?
        .lines()
        .filter(|row| row.starts_with('|'))
        .collect::<BTreeSet<_>>();
    result.push_str("| Package | Version | License |\n| --- | --- | --- |\n");
    for package in packages.values() {
        let Package {
            name,
            version,
            license,
            ..
        } = package;
        let license = license.replace('/', " OR ");
        let row = format!(
            "| [{name}](https://crates.io/crates/{name}/{version}) | {version} | {license} |"
        );
        if !rows.contains(row.as_str()) {
            return Err(error(format!("Missing or stale THIRD_PARTY entry: {row}")));
        }
        writeln!(result, "{row}").unwrap();
    }
    Ok(result)
}

#[derive(Default)]
pub(super) struct Appendix {
    index: String,
    texts: BTreeMap<String, usize>,
}

impl Appendix {
    pub(super) fn add(&mut self, source: &str, text: &str) -> io::Result<()> {
        let text = text.replace("\r\n", "\n");
        let key = text.trim_end();
        if key.is_empty() {
            return Err(error(format!("Empty text: {source}")));
        }
        let next = self.texts.len() + 1;
        let id = self.texts.entry(key.to_owned()).or_insert(next);
        writeln!(self.index, "  {source} [{id}]").unwrap();
        Ok(())
    }

    // Only the hash-pinned toolchain template is accepted. Preserve its file
    // hierarchy and all prose, replacing repeated <pre> blocks with references.
    fn library(&mut self, html: &str) -> io::Result<()> {
        fn decode(s: &str) -> String {
            s.replace("&#34;", "\"")
                .replace("&#39;", "'")
                .replace("&#60;", "<")
                .replace("&#62;", ">")
                .replace("&#38;", "&")
        }
        let mut depth = 0usize;
        let mut blocks = html.split("<pre>");
        let mut prose = blocks.next().unwrap();
        let mut count = 0;
        loop {
            for line in prose.lines() {
                if line.trim() == "</div>" {
                    depth = depth
                        .checked_sub(1)
                        .ok_or_else(|| error("Unexpected Rust notice layout"))?;
                }
                let mut plain = String::new();
                for part in line.split('<') {
                    plain.push_str(part.split_once('>').map_or(part, |(_, text)| text));
                }
                if !plain.trim().is_empty() {
                    writeln!(self.index, "{}{}", "  ".repeat(depth), decode(plain.trim())).unwrap();
                }
                if line.trim().starts_with("<div ") {
                    depth += 1;
                }
            }
            let Some(block) = blocks.next() else { break };
            let (text, tail) = block
                .split_once("</pre>")
                .ok_or_else(|| error("Incomplete Rust notice"))?;
            self.add("Rust", &decode(text.trim_start_matches(['\r', '\n'])))?;
            count += 1;
            prose = tail;
        }
        if count == 0 || count != html.matches("<details>").count() || depth != 0 {
            return Err(error("Unexpected Rust notice layout"));
        }
        Ok(())
    }

    pub(super) fn finish(self, mut output: String) -> String {
        let mut entries: Vec<_> = self.texts.into_iter().collect();
        entries.sort_by_key(|(_, id)| *id);
        let mut body = self.index;
        for (text, id) in entries {
            writeln!(body, "\n[{id}]\n{text}").unwrap();
        }
        let fence = "~".repeat(
            body.split(|c| c != '~')
                .map(str::len)
                .max()
                .unwrap_or_default()
                .max(2)
                + 1,
        );
        writeln!(output,"\n## Appendix\n\n<details>\n<summary>Sources, copyright notices and license texts</summary>\n\n{fence}text\n{body}{fence}\n\n</details>").unwrap();
        output
    }
}

// Cargo's compiler-artifact stream omits the precompiled standard library.
fn include_standard_library(folder: &Path, output: &mut Appendix) -> io::Result<()> {
    let pins: BTreeMap<String, String> =
        serde_json::from_slice(&fs::read(folder.join("library.json"))?)?;
    let sysroot = std::process::Command::new("rustc")
        .args(["--print", "sysroot"])
        .output()?;
    if !sysroot.status.success() || !pins.contains_key("COPYRIGHT-library.html") {
        return Err(error("Missing Rust standard library inventory"));
    }
    let location = String::from_utf8(sysroot.stdout).map_err(io::Error::other)?;
    let docs = Path::new(location.trim_end()).join("share/doc/rust");
    for (file, digest) in pins {
        let bytes = fs::read(docs.join(&file))?;
        if format!("{:x}", Sha256::digest(&bytes)) != digest {
            return Err(error(format!("Rust toolchain notice mismatch: {file}")));
        }
        let text = std::str::from_utf8(&bytes).map_err(error_utf8)?;
        if file == "COPYRIGHT-library.html" {
            output.library(text)?;
        } else {
            output.add(&file, text)?;
        }
    }
    Ok(())
}

#[derive(Deserialize)]
struct Original {
    #[serde(default)]
    package_license: bool,
    name: String,
    version: String,
    file: String,
    sha256: String,
    url: String,
}

#[derive(Deserialize)]
struct Excerpt {
    name: String,
    version: String,
    path: String,
    first: usize,
    last: usize,
}

#[derive(Deserialize)]
struct Manifest {
    package: Metadata,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Metadata {
    name: String,
    version: String,
    license: Option<String>,
    license_file: Option<String>,
}

fn notice(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap().to_ascii_lowercase();
    [
        "license",
        "licence",
        "copyright",
        "notice",
        "copying",
        "authors",
        "unlicense",
        "patents",
        "third_party",
        "third-party",
        "thirdparty",
    ]
    .iter()
    .any(|prefix| name.starts_with(prefix))
        || name.ends_with(".license")
        || name.ends_with("_license")
}

fn lines(bytes: &[u8], first: usize, last: usize) -> io::Result<Vec<u8>> {
    if first == 0 || last < first {
        return Err(error("Invalid notice range"));
    }
    let mut result = Vec::new();
    let mut lines = bytes.split_inclusive(|b| *b == b'\n').skip(first - 1);
    for _ in first..=last {
        result.extend(lines.next().ok_or_else(|| error("Short notice range"))?);
    }
    Ok(result)
}

pub fn verified(path: &Path, expected: &str) -> io::Result<Vec<u8>> {
    let bytes = fs::read(path).map_err(|e| error(format!("{}: {e}", path.display())))?;
    if format!("{:x}", Sha256::digest(&bytes)) != expected {
        return Err(error(format!(
            "Notice input checksum mismatch: {}",
            path.display()
        )));
    }
    Ok(bytes)
}

impl Package {
    fn add(&mut self, files: &mut Files, source: String, bytes: Vec<u8>) -> io::Result<()> {
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return Err(error(format!("Empty notice: {source}")));
        }
        let hash = format!("{:x}", Sha256::digest(&bytes));
        files.entry(hash.clone()).or_insert(bytes);
        if self.texts.insert(source.clone(), hash).is_some() {
            return Err(error(format!("Duplicate notice: {source}")));
        }
        Ok(())
    }

    fn read(
        &mut self,
        folder: &Path,
        originals: &[Original],
        excerpts: &[Excerpt],
        files: &mut Files,
    ) -> io::Result<()> {
        let bytes = verified(&self.archive, &self.checksum)?;
        let prefix = format!("{}-{}/", self.name, self.version);
        let mut wanted: Vec<_> = excerpts
            .iter()
            .filter(|e| e.name == self.name && e.version == self.version)
            .collect();
        let mut manifest = None;
        for entry in tar::Archive::new(GzDecoder::new(bytes.as_slice())).entries()? {
            let mut entry = entry?;
            let member =
                String::from_utf8(entry.path_bytes().into_owned()).map_err(io::Error::other)?;
            let path = member
                .strip_prefix(&prefix)
                .ok_or_else(|| error("Unexpected crate directory"))?;
            if !entry.header().entry_type().is_file() {
                continue;
            }
            if path != "Cargo.toml" && !notice(path) && !wanted.iter().any(|e| e.path == path) {
                continue;
            }
            let mut data = Vec::new();
            entry.read_to_end(&mut data)?;
            if path == "Cargo.toml" {
                let parsed: Manifest = toml::from_slice(&data).map_err(io::Error::other)?;
                manifest = Some(parsed.package);
            }
            for range in wanted.extract_if(.., |e| e.path == path) {
                let source = format!("{path}#L{}-L{}", range.first, range.last);
                self.add(files, source, lines(&data, range.first, range.last)?)?;
            }
            if notice(path) {
                self.add(files, path.into(), data)?;
            }
        }
        if let Some(e) = wanted.first() {
            return Err(error(format!("Missing embedded notice in {}", e.path)));
        }
        let meta = manifest.ok_or_else(|| error("Missing Cargo.toml"))?;
        if meta.name != self.name || meta.version != self.version {
            return Err(error("Cargo package identity mismatch"));
        }
        self.license = meta
            .license
            .or_else(|| meta.license_file.clone())
            .ok_or_else(|| error("Missing license declaration"))?;
        if let Some(path) = meta.license_file
            && !self.texts.contains_key(&path)
        {
            return Err(error(format!("Missing declared license: {path}")));
        }
        let mut licensed = self.texts.iter().any(|(path, hash)| {
            let name = path.to_ascii_lowercase();
            !name.contains('/')
                && (["license", "licence", "copying", "unlicense"]
                    .iter()
                    .any(|word| name.starts_with(word))
                    || (name == "copyright" && files[hash].starts_with(b"MIT License")))
        });
        for item in originals {
            if item.name == self.name && item.version == self.version {
                gatekit_packages::path::relative(&item.file)?;
                let bytes = verified(&folder.join(&item.file), &item.sha256)?;
                self.add(files, item.url.clone(), bytes)?;
                licensed |= item.package_license;
            }
        }
        if !licensed {
            return Err(error("Missing package license text"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};

    #[test]
    fn appendix_reuses_text_and_keeps_references() -> io::Result<()> {
        let mut appendix = Appendix::default();
        appendix.add("cargo", "A <B> ~~~\r\n")?;
        appendix.library(
            "<details><summary>license</summary><pre>\nA &#60;B&#62; ~~~\n</pre></details>",
        )?;
        assert!(appendix.add("blank", " ").is_err());
        let output = appendix.finish(String::new());
        assert!(output.contains("cargo [1]"));
        assert!(output.contains("Rust [1]"));
        assert!(output.contains("~~~~text"));
        assert_eq!(output.matches("A <B>").count(), 1);
        Ok(())
    }

    #[test]
    fn missing_and_unpinned_build_records_fail() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut artifacts = Artifacts::default();
        assert!(artifacts.record(&root, "test", b"").is_err());
        let unknown = br#"{"reason":"compiler-artifact","package_id":"registry+https://example.org#test@0.1.0","manifest_path":"Cargo.toml","features":[],"filenames":[]}
{"reason":"build-finished","success":true}"#;
        assert!(
            artifacts
                .record(&root, "test", unknown)
                .unwrap_err()
                .to_string()
                .contains("Unrecognized Cargo source")
        );
    }

    #[test]
    fn nested_texts_cannot_replace_a_missing_package_license() -> io::Result<()> {
        let file = std::env::temp_dir().join(format!("{}.crate", gatekit_game::profile::unique()?));
        let mut archive = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        for (name, bytes) in [
            (
                "Cargo.toml",
                "[package]\nname='test'\nversion='1.0.0'\nlicense='MIT'",
            ),
            ("vendor/LICENSE", "same\r\n"),
            ("vendor/NOTICE.txt", "same\r\n"),
            ("image.svg.LICENSE", "image"),
            ("src/lib.rs", "first\nsecond\r\nthird"),
        ] {
            let mut header = tar::Header::new_gnu();
            header.set_size(bytes.len() as u64);
            header.set_cksum();
            archive.append_data(&mut header, format!("test-1.0.0/{name}"), bytes.as_bytes())?;
        }
        let bytes = archive.into_inner()?.finish()?;
        fs::write(&file, &bytes)?;
        let mut package = Package {
            name: "test".into(),
            version: "1.0.0".into(),
            checksum: format!("{:x}", Sha256::digest(&bytes)),
            archive: file.clone(),
            wasm_libraries: BTreeSet::new(),
            license: String::new(),
            texts: BTreeMap::new(),
        };
        let mut files = Files::new();
        let range = Excerpt {
            name: "test".into(),
            version: "1.0.0".into(),
            path: "src/lib.rs".into(),
            first: 2,
            last: 2,
        };
        let result = package.read(Path::new("."), &[], &[range], &mut files);
        assert!(verified(&file, "wrong").is_err());
        fs::remove_file(file)?;
        assert_eq!(
            result.unwrap_err().to_string(),
            "Missing package license text"
        );
        assert_eq!(package.texts.len(), 4);
        assert_eq!(files.len(), 3);
        assert_eq!(files[&package.texts["src/lib.rs#L2-L2"]], b"second\r\n");
        assert_eq!(files[&package.texts["vendor/NOTICE.txt"]], b"same\r\n");
        assert!(lines(b"a\n", 1, 2).is_err());
        Ok(())
    }
}
