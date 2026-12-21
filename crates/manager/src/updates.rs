//! Public GitHub releases supply portable ZIP bundles and single-file GKM mods.
use crate::{
    Job,
    catalog::{self, atomic},
};
use clap::{Args, Subcommand};
use gatekit_game::{self as game, player, profiles, release};
use semver::Version;
use serde_json::{Value, json};
use std::{
    env,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

const MANAGER: &str = "GateKit-Manager.zip";
const TOOLS: &str = "GateKit-Tools.zip";
mod handoff;
pub use handoff::{replace, retire};

pub(crate) fn recover(root: &Path) -> io::Result<()> {
    let root = game::profile::resolve(root)?;
    release::recover_bundle(&root, true, |_| Ok(()))?;
    handoff::recover(&root)
}
#[derive(Args)]
#[group(skip)]
pub struct Update {
    #[arg(long, conflicts_with = "check")]
    from: Option<PathBuf>,
    #[arg(long)]
    pub(crate) check: bool,
    #[arg(long, requires = "check")]
    daily: bool,
}
#[derive(Subcommand)]
pub enum Tools {
    Status,
    Verify,
    Install {
        #[arg(long)]
        from: Option<PathBuf>,
        #[arg(long)]
        dest: Option<PathBuf>,
    },
    Repair {
        #[arg(long)]
        from: Option<PathBuf>,
    },
    Update(Update),
    Remove {
        #[arg(long)]
        confirm: bool,
    },
}
pub fn repo(url: &str) -> io::Result<&str> {
    let path = url
        .trim_end_matches('/')
        .strip_prefix("https://github.com/")
        .unwrap_or(url);
    let path = path.strip_suffix(".git").unwrap_or(path);
    if path.split('/').count() != 2
        || path.split('/').any(|s| {
            s.is_empty()
                || s.len() > 100
                || matches!(s, "." | "..")
                || !s
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        })
    {
        return Err(io::Error::other(
            "Expected a public https://github.com/OWNER/REPOSITORY URL",
        ));
    }
    Ok(path)
}
fn read(file: &Path) -> io::Result<Value> {
    game::validate_writable_file(file)?;
    if fs::metadata(file)?.len() > 8 << 20 {
        return Err(io::Error::other("Oversized metadata"));
    }
    Ok(serde_json::from_reader(File::open(file)?)?)
}
fn save_settings(s: &Value) -> io::Result<()> {
    atomic(
        &catalog::settings()?.join("manager.json"),
        &serde_json::to_vec_pretty(&json!({"tools":s["tools"],"repository":s["repository"]}))?,
    )
}
pub fn settings(repository: Option<String>) -> io::Result<Value> {
    let home = profiles::home()?;
    let file = catalog::settings()?.join("manager.json");
    let mut conf = if file.try_exists()? {
        read(&file)?
    } else {
        json!({"repository":read(&home.join("gatekit-release.json")).ok().and_then(|v|v["repository"].as_str().map(str::to_owned))})
    };
    conf["home"] = json!(home);
    conf["version"] = json!(env!("CARGO_PKG_VERSION"));
    let application = game::profile::resolve(env::current_exe()?.parent().unwrap())?;
    match handoff::report(&application) {
        Ok(Some(report)) => conf["last_update"] = report,
        Ok(None) => {}
        Err(error) => conf["warning"] = json!(error.to_string()),
    }
    if !conf["tools"].is_string() {
        conf["tools"] = json!(home.join("Tools"));
    }
    if let Some(url) = repository {
        if !url.is_empty() {
            repo(&url)?;
        }
        conf["repository"] = json!(url);
        save_settings(&conf)?;
    }
    Ok(conf)
}
fn select(meta: &Value, target: Option<&str>) -> io::Result<Value> {
    let tag = meta["tag_name"].as_str().unwrap_or("");
    let version = Version::parse(tag.strip_prefix('v').unwrap_or(tag))
        .map_err(|_| io::Error::other("The latest release tag is not a semantic version"))?;
    // Only a project requesting an exact SDK tag may opt into a prerelease.
    let pinned_preview = target == Some("GateKit-SDK.zip") && !version.pre.is_empty();
    if meta["draft"] != false
        || meta["prerelease"] != pinned_preview
        || (!version.pre.is_empty() && !pinned_preview)
    {
        return Err(io::Error::other("Unexpected release channel"));
    }
    let options = meta["assets"]
        .as_array()
        .ok_or_else(|| io::Error::other("Missing release assets"))?;
    let bundle = matches!(target, Some(MANAGER | TOOLS | "GateKit-SDK.zip"));
    let matches: Vec<_> = options
        .iter()
        .filter(|a| {
            let name = a["name"].as_str().unwrap_or_default();
            if !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-.+".contains(&c))
            {
                return false;
            }
            if bundle {
                return Some(name) == target;
            }
            if !Path::new(name)
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("gkm"))
            {
                return false;
            }
            match target {
                Some(t) => {
                    name.eq_ignore_ascii_case(&format!("{t}-{version}.gkm"))
                        || name.eq_ignore_ascii_case(&format!("{t}.gkm"))
                }
                None => true,
            }
        })
        .collect();
    let [item] = matches.as_slice() else {
        return Err(io::Error::other(if bundle {
            "Missing or ambiguous ZIP asset"
        } else {
            "Missing or ambiguous GKM asset"
        }));
    };
    let size = item["size"]
        .as_u64()
        .filter(|s| (1..=2 << 30).contains(s))
        .ok_or_else(|| io::Error::other("Invalid archive size"))?;
    let digest = item["digest"]
        .as_str()
        .and_then(|s| s.strip_prefix("sha256:"))
        .filter(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit()))
        .ok_or_else(|| io::Error::other("Missing SHA-256"))?;
    Ok(
        json!({"version":version.to_string(),"asset":item["name"],"digest":digest,"size":size,"tag":tag}),
    )
}
pub(super) fn sdk(version: &str, job: &Job) -> io::Result<FileSource> {
    let version = Version::parse(version).map_err(io::Error::other)?;
    let settings = settings(None)?;
    let url = settings["repository"].as_str().ok_or_else(|| {
        io::Error::other("Configure the GateKit repository or supply --sdk-archive")
    })?;
    let mut bytes = Vec::new();
    release::github(
        true,
        &format!("/repos/{}/releases/tags/v{version}", repo(url)?),
        &mut bytes,
        2 << 20,
    )?;
    let item = select(&serde_json::from_slice(&bytes)?, Some("GateKit-SDK.zip"))?;
    if item["tag"] != format!("v{version}") {
        return Err(io::Error::other("SDK tag mismatch"));
    }
    fetch(url, &item, job)
}
fn latest(url: &str, target: Option<&str>, daily: bool) -> io::Result<Value> {
    use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
    if url.is_empty() {
        return Err(io::Error::other("No update repository configured"));
    }
    let project = repo(url)?;
    let folder = player::directory(&profiles::home()?, "Cache")?;
    let file = folder.join("releases.json");
    let key = format!(
        "{:016x}",
        BuildHasherDefault::<DefaultHasher>::default().hash_one(project)
    );
    let now = UNIX_EPOCH.elapsed().map_err(io::Error::other)?.as_secs();
    let mut entries = if file.try_exists()? {
        read(&file).unwrap_or_else(|_| json!({}))
    } else {
        json!({})
    };
    if !entries.is_object() {
        entries = json!({})
    }
    if !daily
        || entries[&key]["project"] != project
        || !entries[&key]["at"]
            .as_u64()
            .is_some_and(|at| now >= at && now - at < 86400)
    {
        let mut buf = vec![];
        let response = release::github(
            true,
            &format!("/repos/{project}/releases/latest"),
            &mut buf,
            2 << 20,
        )
        .and_then(|_| serde_json::from_slice::<Value>(&buf).map_err(io::Error::other));
        let row = match response {
            Ok(data) => {
                json!({"project":project,"at":now,"release":{"tag_name":data["tag_name"],"draft":data["draft"],"prerelease":data["prerelease"],"assets":data["assets"].as_array().into_iter().flatten().map(|a|json!({"name":a["name"],"size":a["size"],"digest":a["digest"]})).collect::<Vec<_>>()}})
            }
            Err(e) => json!({"project":project,"at":now,"error":e.to_string()}),
        };
        entries[&key] = row;
        let map = entries.as_object_mut().unwrap();
        map.retain(|_, v| now.saturating_sub(v["at"].as_u64().unwrap_or(0)) < 86400);
        if map.len() > 256 || serde_json::to_vec(&entries)?.len() > 4 << 20 {
            entries = json!({key.clone():entries[&key]})
        }
        atomic(&file, &serde_json::to_vec(&entries)?)?;
    }
    if let Some(e) = entries[&key]["error"].as_str() {
        return Err(io::Error::other(e.to_owned()));
    }
    select(&entries[&key]["release"], target)
}
pub struct FileSource {
    pub path: PathBuf,
    _temporary: Option<Temporary>,
}

/// Downloads and detached installers bridge a writer and a reader that
/// accepts only read sharing. Check the same NTFS object at each handoff.
struct Temporary {
    path: PathBuf,
    _route: Vec<File>,
    identity: Option<[u32; 3]>,
    reader: Option<File>,
}

fn identity(file: &File) -> io::Result<[u32; 3]> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok([
        info.dwVolumeSerialNumber,
        info.nFileIndexHigh,
        info.nFileIndexLow,
    ])
}

impl Temporary {
    fn stage(path: &Path, write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<Self> {
        let route = player::hold_route(path.parent().unwrap())?;
        let mut file = gatekit_session::publication::new_artifact(path)?;
        let prepared = (|| {
            write(&mut file)?;
            file.sync_all()?;
            gatekit_session::publication::confirm_artifact(&file, path)?;
            identity(&file)
        })();
        let id = match prepared {
            Ok(id) => id,
            Err(error) => {
                gatekit_session::publication::confirm_artifact(&file, path)?;
                profiles::remove_artifact(file)?;
                return Err(error);
            }
        };
        drop(file);
        let mut owned = Self {
            path: path.to_owned(),
            _route: route,
            identity: Some(id),
            reader: None,
        };
        let reader = gatekit_session::pin(path, false)?;
        game::validate_private_handle(&reader, path)?;
        if identity(&reader)? != id {
            return Err(io::Error::other("Update file replaced during publication"));
        }
        owned.reader = Some(reader);
        Ok(owned)
    }

    fn handoff(mut self) {
        self.identity = None;
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        drop(self.reader.take());
        if let Some(id) = self.identity
            && let Some(file) = gatekit_session::publication::closed_artifact(&self.path)
            && identity(&file).ok() == Some(id)
        {
            let _ = profiles::remove_artifact(file);
        }
    }
}
struct Download<'a> {
    file: &'a mut File,
    job: &'a Job<'a>,
    total: u64,
    expected: u64,
}
impl io::Write for Download<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.file.write(buf)?;
        let old = self.total;
        self.total += n as u64;
        if old >> 20 != self.total >> 20 {
            // Write::write_all retries Interrupted, so stop the transport with a terminal error.
            self.job
                .step(format!(
                    "Downloading {}/{} MiB",
                    self.total >> 20,
                    self.expected.div_ceil(1 << 20)
                ))
                .map_err(io::Error::other)?;
        }
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}
fn fetch(url: &str, item: &Value, job: &Job) -> io::Result<FileSource> {
    job.step("Downloading release archive")?;
    let folder = player::directory(&profiles::home()?, "Temp")?;
    let suffix = if item["asset"].as_str().is_some_and(|s| s.ends_with(".zip")) {
        "zip"
    } else {
        "gkm"
    };
    let path = folder.join(format!("download-{:016x}.{suffix}", catalog::random()?));
    let bytes = item["size"].as_u64().unwrap();
    let temporary = Temporary::stage(&path, |file| {
        let mut output = Download {
            file,
            job,
            total: 0,
            expected: bytes,
        };
        release::github(
            false,
            &format!(
                "/{}/releases/download/{}/{}",
                repo(url)?,
                item["tag"].as_str().unwrap(),
                item["asset"].as_str().unwrap()
            ),
            &mut output,
            bytes,
        )
    })?;
    job.step("Verifying SHA-256")?;
    if path.metadata()?.len() != bytes || game::digest(&path)? != item["digest"] {
        return Err(io::Error::other("Release checksum or size mismatch"));
    }
    Ok(FileSource {
        path,
        _temporary: Some(temporary),
    })
}
pub(super) fn download_package(url: &str, job: &Job) -> io::Result<(FileSource, String)> {
    let release = latest(url, None, false)?;
    let version = release["version"].as_str().unwrap().to_owned();
    Ok((fetch(url, &release, job)?, version))
}
pub struct Artifact {
    pub file: Option<FileSource>,
    pub status: Value,
}
impl Update {
    pub fn artifact(
        &self,
        url: Option<&str>,
        installed: &str,
        target: Option<&str>,
        job: &Job,
    ) -> io::Result<Artifact> {
        if let Some(path) = &self.from {
            return Ok(Artifact {
                file: Some(FileSource {
                    path: game::profile::resolve(path)?,
                    _temporary: None,
                }),
                status: json!({}),
            });
        }
        let source = url.unwrap_or_default();
        let selected = latest(source, target, self.daily).and_then(|item| {
            if Version::parse(item["version"].as_str().unwrap()).map_err(io::Error::other)?
                <= Version::parse(installed).map_err(io::Error::other)?
            {
                return Err(io::Error::other("No newer stable version"));
            }
            Ok(item)
        });
        match selected {
            Err(e) if self.check => Ok(Artifact {
                file: None,
                status: json!({"available":false,"reason":e.to_string()}),
            }),
            Err(e) => Err(e),
            Ok(mut item) => {
                let file = if self.check {
                    None
                } else {
                    Some(fetch(source, &item, job)?)
                };
                item["available"] = json!(true);
                Ok(Artifact { file, status: item })
            }
        }
    }
}
pub fn tools(action: Tools, job: &Job) -> io::Result<Value> {
    let mut s = settings(None)?;
    let mut root = PathBuf::from(s["tools"].as_str().unwrap());
    if let Tools::Install {
        dest: Some(path), ..
    } = &action
    {
        root = std::path::absolute(path)?;
    }
    if root == profiles::home()? {
        return Err(io::Error::other("Use a separate tools directory"));
    }
    release::recover_bundle(&root, false, |p| {
        job.step(format!("{} {}/{}", p.phase, p.done, p.total))
    })?;
    let manifest = root.join("gatekit-release.json");
    let installed = manifest.try_exists()?;
    let existing = if installed {
        read(&manifest)?
    } else {
        json!({})
    };
    let url = s["repository"]
        .as_str()
        .or_else(|| existing["repository"].as_str());
    let updating = matches!(action, Tools::Update(_));
    let opts = match action {
        Tools::Status | Tools::Verify => {
            if !installed {
                return Ok(
                    json!({"path":root,"installed":false,"ready":false,"missing":[],"bytes":0,"repository":url}),
                );
            }
            let verify = matches!(action, Tools::Verify);
            let mut status = release::inspect_bundle(&root, false, verify, |done, total| {
                let label = if verify {
                    "Verifying tools"
                } else {
                    "Checking files"
                };
                job.step(format!("{label} {done}/{total}"))
            })?;
            status["repository"] = json!(url);
            return Ok(status);
        }
        Tools::Remove { confirm } => {
            if !confirm {
                return Err(io::Error::other("Use --confirm to remove managed tools"));
            }
            job.step("Removing tools")?;
            return release::apply_checked(&root, None, false, |p| {
                job.step(format!("{} {}/{}", p.phase, p.done, p.total))
            });
        }
        Tools::Install { from, .. } | Tools::Repair { from } => Update {
            from,
            check: false,
            daily: false,
        },
        Tools::Update(opts) => opts,
    };
    let artifact = opts.artifact(
        url,
        if opts.check || updating {
            existing["version"].as_str().unwrap_or("0.0.0")
        } else {
            "0.0.0"
        },
        Some(TOOLS),
        job,
    )?;
    let Some(file) = artifact.file else {
        return Ok(artifact.status);
    };
    job.step("Verifying tools")?;
    let _archive = gatekit_session::pin(&file.path, false)?;
    verify_bundle(&file.path, false, &artifact.status)?;
    let result = release::apply_checked(&root, Some(&file.path), false, |p| {
        job.step(format!("{} {}/{}", p.phase, p.done, p.total))
    })?;
    s["tools"] = json!(root);
    save_settings(&s)?;
    Ok(result)
}
fn verify_bundle(path: &Path, manager: bool, status: &Value) -> io::Result<String> {
    let version = release::archive_version(path, manager)?;
    Version::parse(&version).map_err(io::Error::other)?;
    if status["version"].as_str().is_some_and(|v| v != version) {
        return Err(io::Error::other("Archive version differs from release tag"));
    }
    Ok(version)
}
pub fn manager(opts: Update, job: &Job) -> io::Result<Value> {
    let s = settings(None)?;
    let artifact = opts.artifact(
        s["repository"].as_str(),
        env!("CARGO_PKG_VERSION"),
        Some(MANAGER),
        job,
    )?;
    let Some(file) = artifact.file else {
        return Ok(artifact.status);
    };
    let _archive = gatekit_session::pin(&file.path, false)?;
    let version = verify_bundle(&file.path, true, &artifact.status)?;
    job.step("Preparing manager replacement")?;
    let root = game::profile::resolve(env::current_exe()?.parent().unwrap())?;
    let worker = handoff::schedule(&root, &file.path, job)?;
    Ok(
        json!({"pending":true,"version":version,"worker":worker,"message":"Close GateKit Manager to complete the update"}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn temporary_cleanup_preserves_a_same_content_replacement() -> io::Result<()> {
        let parent = game::profile::resolve(env::current_exe()?.parent().unwrap())?;
        let dir = parent.join(game::profile::unique()?);
        fs::create_dir(&dir)?;
        let path = dir.join("download.zip");
        let original = dir.join("moved.zip");
        let mut temp = Temporary::stage(&path, |file| io::Write::write_all(file, b"original"))?;
        assert!(fs::rename(&path, &original).is_err());
        drop(temp.reader.take());
        fs::rename(&path, &original)?;
        fs::write(&path, b"original")?;
        drop(temp);
        assert_eq!(fs::read(&path)?, b"original");
        assert_eq!(fs::read(&original)?, b"original");
        fs::remove_file(original)?;
        fs::remove_file(path)?;
        fs::remove_dir(dir)
    }

    #[test]
    fn repositories_are_public_github_only() {
        assert_eq!(repo("https://github.com/Test/Kit.git").unwrap(), "Test/Kit");
        for url in ["", "https://invalid.example/a/b", "../b", "a/b?q", "a/b/c"] {
            assert!(repo(url).is_err());
        }
    }
    #[test]
    fn prereleases_require_an_explicit_sdk_pin() {
        let mut release = json!({"draft":false,"prerelease":true,"tag_name":"v0.1.0-alpha.1",
            "assets":[{"name":"GateKit-SDK.zip","size":42,"digest":format!("sha256:{}","a".repeat(64))}]});
        assert!(select(&release, Some("GateKit-SDK.zip")).is_ok());
        assert!(select(&release, None).is_err());
        release["draft"] = json!(true);
        assert!(select(&release, Some("GateKit-SDK.zip")).is_err());
    }
    #[test]
    fn exact_stable_asset_required() {
        let mut m = json!({"draft":false,"prerelease":false,"tag_name":"v1.2.3","assets":[{"name":TOOLS,"size":42,"digest":format!("sha256:{}","a".repeat(64))}]});
        assert!(select(&m, Some(MANAGER)).is_err());
        assert!(select(&m, Some(TOOLS)).is_ok());
        m["tag_name"] = json!("vv1.2.3");
        assert!(select(&m, Some(TOOLS)).is_err());
        m["tag_name"] = json!("1.2.3");
        m["prerelease"] = json!(true);
        assert!(select(&m, Some(TOOLS)).is_err());
        m["prerelease"] = json!(false);
        m["assets"][0]["digest"] = Value::Null;
        assert!(select(&m, Some(TOOLS)).is_err());
    }
    #[test]
    fn only_gkm_is_a_mod_asset_and_named_updates_are_unambiguous() {
        let asset = |name: &str| json!({"name":name,"size":42,"digest":format!("sha256:{}","a".repeat(64))});
        let mut release = json!({"draft":false,"prerelease":false,"tag_name":"v1.2.3",
           "assets":[asset("Test_Cards-1.2.3.zip"),asset("Test_Cards.pak"),asset(TOOLS)]});
        let target = Some("Test_Cards");
        assert!(select(&release, None).is_err());
        assert!(select(&release, target).is_err());
        release["assets"]
            .as_array_mut()
            .unwrap()
            .push(asset("Test_Cards-1.2.3.GKM"));
        assert_eq!(select(&release, None).unwrap()["version"], "1.2.3");
        assert_eq!(
            select(&release, target).unwrap()["asset"],
            "Test_Cards-1.2.3.GKM"
        );
        release["assets"]
            .as_array_mut()
            .unwrap()
            .push(asset("Second.gkm"));
        assert!(select(&release, None).is_err());
        assert!(select(&release, target).is_ok());
        release["assets"]
            .as_array_mut()
            .unwrap()
            .push(asset("Test_Cards.gkm"));
        assert!(select(&release, target).is_err());
        assert_eq!(select(&release, Some(TOOLS)).unwrap()["asset"], TOOLS);
        release["assets"] = json!([asset("../bad.gkm"), asset(".gkm")]);
        assert!(select(&release, None).is_err());
    }
}
