//! Hash the same streams for validation and packaging. A validation run
//! skips the destination and does not require Cargo or writable sources.
use super::*;
use gatekit_session::packages::{
    build_index,
    source::{Layout, ProjectFile, regular},
};

#[derive(Default)]
pub(super) struct Assembly<'a> {
    dir: Option<&'a Path>,
    layout: Layout,
    files: BTreeMap<String, String>,
    lengths: BTreeMap<String, u64>,
    inputs: Vec<ProjectFile>,
}

#[derive(Default)]
struct Sink {
    file: Option<File>,
    digest: Sha256,
}
impl Write for Sink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if let Some(file) = &mut self.file {
            file.write_all(bytes)?;
        }
        self.digest.update(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        if let Some(file) = &mut self.file {
            file.flush()?;
        }
        Ok(())
    }
}

impl Assembly<'_> {
    fn put(
        &mut self,
        name: &str,
        length: u64,
        copy: impl FnOnce(&mut Sink) -> io::Result<()>,
    ) -> io::Result<()> {
        self.layout.add(name, Some((self.files.len(), length)))?;
        let mut sink = Sink {
            file: self.dir.map(|dir| create(dir, name)).transpose()?,
            ..Default::default()
        };
        copy(&mut sink)?;
        self.files
            .insert(name.into(), format!("{:x}", sink.digest.finalize()));
        self.lengths.insert(name.into(), length);
        Ok(())
    }

    pub(super) fn bytes(&mut self, name: &str, bytes: &[u8]) -> io::Result<()> {
        if self.dir.is_none() {
            self.inputs.push(ProjectFile::Generated(bytes.to_owned()));
        }
        self.put(name, bytes.len() as u64, |sink| sink.write_all(bytes))
    }
    pub(super) fn copy(&mut self, name: &str, source: &mut Source, file: &str) -> io::Result<()> {
        if self.dir.is_none() {
            self.inputs.push(ProjectFile::Pinned(source.pinned(file)?));
        }
        self.put(name, source.size(file)?, |sink| source.copy(file, sink))
    }
}

impl Content {
    pub fn assemble(
        mut self,
        root: &Path,
        output: Option<&Path>,
        manifest: &mut Manifest,
        build: Option<&Build>,
        entry: Option<&[u8]>,
    ) -> io::Result<Index> {
        let mut stage = Assembly {
            dir: output,
            ..Default::default()
        };
        stage.bytes(
            "manifest.toml",
            toml::to_string(manifest)
                .map_err(io::Error::other)?
                .as_bytes(),
        )?;
        let base = root.join("package");
        let mut files = BTreeSet::new();
        if base.try_exists()? {
            let mut source = Source::folder(&base)?;
            files.extend(source.files().cloned());
            for file in &files {
                if file == "content.pak" {
                    standalone::validate(&base.join(file))?;
                }
                stage.copy(file, &mut source, file)?;
            }
        }
        if let Some(cfg) = build
            && !cfg.files.is_empty()
            && cfg.files != files
        {
            return Err(fail(&format!(
                "Package inventory mismatch: {:?}",
                cfg.files.symmetric_difference(&files).collect::<Vec<_>>()
            )));
        }
        if build.is_some() || entry.is_some() {
            let name = manifest
                .entry
                .as_deref()
                .ok_or_else(|| fail("Missing entry"))?;
            component(name)?;
            if let Some(bytes) = entry {
                stage.bytes(name, bytes)?;
            } else if output.is_some() || files.contains(name) {
                return Err(fail("Expected a separate compiled entry"));
            }
        }
        for name in ["LICENSE", "THIRD_PARTY.md"] {
            let mut file = match regular(&root.join(name)) {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            if output.is_none() {
                stage.inputs.push(ProjectFile::Pinned(file.try_clone()?));
            }
            stage.put(name, file.metadata()?.len(), |sink| {
                io::copy(&mut file, sink).map(drop)
            })?;
        }
        self.collect(root, manifest, &mut stage)?;
        for path in manifest.resources.values() {
            if !stage.files.contains_key(path)
                && !stage
                    .files
                    .keys()
                    .any(|f| f.strip_prefix(path).is_some_and(|p| p.starts_with('/')))
            {
                return Err(fail(&format!("Missing package resource: {path}")));
            }
        }
        for name in manifest
            .entry
            .iter()
            .filter(|_| build.is_none())
            .chain(manifest.deploy.values())
            .chain(manifest.generators.values().map(|g| &g.wasm))
            .chain(manifest.icon.iter())
            .chain(manifest.banner.iter())
        {
            if !stage.files.contains_key(name) {
                return Err(fail(&format!("Missing package file: {name}")));
            }
        }
        let index = build_index(manifest, &stage.files, self.index(root)?, |name| {
            Ok(stage.lengths[name])
        })?;
        let encoded = index.encode()?;
        if output.is_none() {
            stage.layout.add(
                "index.cbor",
                Some((stage.inputs.len(), encoded.len() as u64)),
            )?;
            stage.inputs.push(ProjectFile::Generated(encoded));
            let mut source = Source::project(root, stage.layout, stage.inputs)?;
            let mut checked = gatekit_session::packages::validate::manifest(
                &source.bytes("manifest.toml", 64 << 10)?,
            )?;
            source.check_assets(&mut checked, build.is_some() && entry.is_none())?;
            *manifest = checked;
        } else {
            stage.bytes("index.cbor", &encoded)?;
        }
        Ok(index)
    }
}
