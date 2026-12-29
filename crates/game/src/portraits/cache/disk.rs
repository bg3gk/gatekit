//! Profile-local immutable layers. A small, disposable revision receipt can
//! locate them before the character banks have been indexed.
use super::*;
use gatekit_session::{
    hold_route, pin,
    publication::{closed_artifact, publish_private, remove_artifact},
    validate_private_handle,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
};

const SPACE: u64 = 128 << 20;
const ENTRY: u64 = 1 << 20;

#[derive(Serialize, Deserialize)]
pub(in crate::portraits) struct Receipt {
    pub layers: Vec<(usize, Key, Key)>,
    pub host: Option<usize>,
    pub warnings: Vec<String>,
}

fn hex(key: &Key) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(64);
    for b in key {
        write!(s, "{b:02x}").unwrap()
    }
    s
}

pub(in crate::portraits) struct Disk {
    dir: PathBuf,
    _route: Vec<File>,
}

impl Disk {
    pub(in crate::portraits) fn open(root: &Path) -> io::Result<Self> {
        let parent = root.join("GateKit");
        let _parent = hold_route(&parent)?;
        let dir = parent.join("Portraits");
        if !dir.try_exists()? {
            fs::create_dir(&dir)?
        }
        let route = hold_route(&dir)?;
        Ok(Self { dir, _route: route })
    }

    fn read(&self, name: &str) -> Option<Vec<u8>> {
        let path = self.dir.join(name);
        let file = pin(&path, false).ok()?;
        validate_private_handle(&file, &path).ok()?;
        let mut data = Vec::new();
        file.take(ENTRY + 1).read_to_end(&mut data).ok()?;
        if data.len() as u64 > ENTRY {
            return None;
        }
        let n = data.len().checked_sub(32)?;
        let digest = Sha256::new()
            .chain_update(name)
            .chain_update(&data[..n])
            .finalize();
        if digest[..] != data[n..] {
            return None;
        }
        data.truncate(n);
        Some(data)
    }

    fn write(
        &self,
        name: &str,
        mut bytes: Vec<u8>,
        confirm: &dyn Fn() -> io::Result<()>,
    ) -> io::Result<()> {
        let digest = Sha256::new()
            .chain_update(name)
            .chain_update(&bytes)
            .finalize();
        bytes.extend(digest);
        if bytes.len() as u64 > ENTRY {
            return Err(io::Error::other("Oversized portrait cache entry"));
        }
        let path = self.dir.join(name);
        publish_private(
            &path,
            Some(&format!(
                "portrait-{}.tmp",
                gatekit_session::publication::unique()?
            )),
            &bytes,
            path.try_exists()?,
            confirm,
        )
    }

    pub(in crate::portraits) fn part(&self, key: Key) -> Option<String> {
        let bytes = self.read(&format!("{}.part", hex(&key)))?;
        Some(hex(&bytes.try_into().ok()?))
    }

    pub(in crate::portraits) fn store_part(
        &self,
        key: Key,
        digest: &str,
        check: &dyn Fn() -> io::Result<()>,
    ) -> io::Result<()> {
        let bytes = parse(digest).ok_or_else(|| io::Error::other("Invalid archive digest"))?;
        self.write(&format!("{}.part", hex(&key)), bytes.to_vec(), check)
    }

    fn decode(
        &self,
        appearance: Key,
        resources: Key,
        bank: Option<&Catalog>,
    ) -> Option<Arc<Layer>> {
        let data = self.read(&format!("{}-{}.layer", hex(&appearance), hex(&resources)))?;
        let split = data.iter().position(|&b| b == b'\n')?;
        let (used, center, eye_y): (BTreeSet<Lookup>, f32, f32) =
            serde_json::from_slice(&data[..split]).ok()?;
        if let Some(bank) = bank
            && bank.fingerprint(&used).ok()? != resources
        {
            return None;
        }
        let image = crate::portraits::avif::decode(&data[split + 1..]).ok()?;
        Some(Arc::new(Layer {
            appearance,
            resources,
            used,
            portrait: render::Portrait {
                image,
                center,
                eye_y,
            },
        }))
    }

    pub(in crate::portraits) fn find(&self, appearance: Key, bank: &Catalog) -> Option<Arc<Layer>> {
        let prefix = format!("{}-", hex(&appearance));
        fs::read_dir(&self.dir).ok()?.flatten().find_map(|entry| {
            let name = entry.file_name();
            let suffix = name
                .to_str()?
                .strip_prefix(&prefix)?
                .strip_suffix(".layer")?;
            self.decode(appearance, parse(suffix)?, Some(bank))
        })
    }

    pub(in crate::portraits) fn load(&self, key: Key) -> Option<(Receipt, Vec<Arc<Layer>>)> {
        let receipt: Receipt =
            serde_json::from_slice(&self.read(&format!("{}.party", hex(&key)))?).ok()?;
        if receipt.layers.len() > 64
            || receipt.layers.iter().any(|(i, _, _)| *i >= 64)
            || receipt.layers.windows(2).any(|pair| pair[0].0 >= pair[1].0)
            || receipt
                .host
                .is_some_and(|host| !receipt.layers.iter().any(|(i, _, _)| *i == host))
        {
            return None;
        }
        let layers = receipt
            .layers
            .iter()
            .map(|&(_, a, r)| self.decode(a, r, None))
            .collect::<Option<_>>()?;
        Some((receipt, layers))
    }

    pub(in crate::portraits) fn store(
        &self,
        key: Option<Key>,
        layers: &[(usize, Arc<Layer>)],
        host: Option<usize>,
        warnings: Vec<String>,
        check: &dyn Fn() -> io::Result<()>,
        confirm: &dyn Fn() -> io::Result<()>,
    ) -> io::Result<()> {
        let mut receipt = Receipt {
            layers: Vec::new(),
            host,
            warnings,
        };
        for (order, l) in layers {
            let name = format!("{}-{}.layer", hex(&l.appearance), hex(&l.resources));
            if self.read(&name).is_none() {
                let mut bytes =
                    serde_json::to_vec(&(&l.used, l.portrait.center, l.portrait.eye_y))?;
                bytes.push(b'\n');
                bytes.extend(crate::portraits::avif::encode(&l.portrait.image)?);
                self.write(&name, bytes, check)?
            }
            receipt.layers.push((*order, l.appearance, l.resources));
        }
        let Some(key) = key else { return Ok(()) };
        self.write(
            &format!("{}.party", hex(&key)),
            serde_json::to_vec(&receipt)?,
            confirm,
        )
    }

    pub(in crate::portraits) fn trim(&self, limit: u64) -> io::Result<()> {
        let mut files = Vec::new();
        let mut total = 0;
        for item in fs::read_dir(&self.dir)? {
            let item = item?;
            let filename = item.file_name();
            let Some(name) = filename.to_str() else {
                continue;
            };
            let stage = name
                .strip_prefix("portrait-")
                .and_then(|s| s.strip_suffix(".tmp"))
                .and_then(|s| s.split_once('-'))
                .is_some_and(|(a, b)| {
                    [a, b]
                        .iter()
                        .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit()))
                });
            let owned = name.strip_suffix(".party").and_then(parse).is_some()
                || name.strip_suffix(".part").and_then(parse).is_some()
                || name
                    .strip_suffix(".layer")
                    .and_then(|s| s.split_once('-'))
                    .is_some_and(|(a, b)| parse(a).is_some() && parse(b).is_some());
            if !owned && !stage {
                continue;
            }
            let Ok(bytes) = gatekit_session::private_allocation(&item.path()) else {
                continue;
            };
            let Ok(modified) = item.metadata().and_then(|m| m.modified()) else {
                continue;
            };
            let bytes = bytes.max(1024);
            total += bytes;
            files.push((!stage, modified, item.path(), bytes));
        }
        files.sort();
        for (complete, _, path, size) in files {
            if complete && total <= limit.min(SPACE) {
                break;
            }
            if let Some(file) = closed_artifact(&path)
                && remove_artifact(file).is_ok()
            {
                total -= size
            }
        }
        Ok(())
    }
}
fn parse(name: &str) -> Option<Key> {
    if name.len() != 64 || !name.is_ascii() {
        return None;
    }
    let mut bytes = [0; 32];
    for (i, b) in bytes.iter_mut().enumerate() {
        *b = u8::from_str_radix(&name[2 * i..2 * i + 2], 16).ok()?
    }
    Some(bytes)
}

#[test]
fn recover_corruption_crash_and_cancel_without_replacing_user_data() -> io::Result<()> {
    let root = std::env::current_exe()?
        .parent()
        .unwrap()
        .join(format!("portrait-cache-{}", crate::profile::unique()?));
    fs::create_dir(&root)?;
    let gate = root.join("GateKit");
    fs::create_dir(&gate)?;
    let root = gatekit_session::resolve(&root)?;
    let folder = gate.join("Portraits");
    fs::write(&folder, b"user")?;
    assert!(Disk::open(&root).is_err());
    assert_eq!(fs::read(&folder)?, b"user");
    fs::remove_file(&folder)?;
    let disk = Disk::open(&root)?;
    let bank = Catalog::default();
    let image = image::RgbaImage::from_pixel(256, 256, image::Rgba([31, 42, 55, 67]));
    let layer = Layer::new(
        [1; 32],
        bank.assets(),
        render::Portrait {
            image: image.clone(),
            center: 128.,
            eye_y: 97.,
        },
    )
    .unwrap();
    let party = [(3, layer.clone())];
    let save = [2; 32];
    let other = [3; 32];
    let check = || Ok(());
    disk.store_part(save, &hex(&other), &check)?;
    assert_eq!(disk.part(save), Some(hex(&other)));
    assert_eq!(disk.part(other), None);
    disk.trim(0)?;
    assert_eq!(disk.part(save), None);
    disk.store(None, &party, None, Vec::new(), &check, &check)?;
    assert_eq!(fs::read_dir(&folder)?.count(), 1);
    disk.store(Some(save), &party, Some(3), Vec::new(), &check, &check)?;
    disk.store(Some(other), &party, None, Vec::new(), &check, &check)?;
    assert_eq!(fs::read_dir(&folder)?.count(), 3);
    assert!(
        disk.store(Some(save), &party, None, Vec::new(), &check, &|| Err(
            io::Error::other("cancel")
        ))
        .is_err()
    );
    let (receipt, layers) = disk.load(save).unwrap();
    assert_eq!(receipt.host, Some(3));
    assert!(
        layers[0]
            .portrait
            .image
            .pixels()
            .zip(image.pixels())
            .all(|(a, b)| a[3].abs_diff(b[3]) <= 2)
    );
    assert!(disk.load(other).unwrap().0.host.is_none());
    disk.store(Some(other), &party, Some(0), Vec::new(), &check, &check)?;
    assert!(disk.load(other).is_none());
    disk.store(
        Some(other),
        &[(3, layer.clone()), (3, layer.clone())],
        None,
        Vec::new(),
        &check,
        &check,
    )?;
    assert!(disk.load(other).is_none());
    let path = folder.join(format!(
        "{}-{}.layer",
        hex(&layer.appearance),
        hex(&layer.resources)
    ));
    fs::write(&path, b"broken")?;
    assert!(disk.load(save).is_none());
    disk.store(Some(save), &party, Some(3), Vec::new(), &check, &check)?;
    let tmp = folder.join("portrait-af01-23.tmp");
    fs::write(&tmp, b"incomplete")?;
    fs::write(folder.join("notes.txt"), b"preserve")?;
    disk.trim(SPACE)?;
    assert!(!tmp.exists());
    assert!(disk.load(save).is_some());
    disk.trim(0)?;
    assert!(disk.load(save).is_none());
    assert_eq!(fs::read(folder.join("notes.txt"))?, b"preserve");
    drop(disk);
    crate::validate_tree(&root, true)?;
    fs::remove_dir_all(root)
}
