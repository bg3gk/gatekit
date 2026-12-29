//! Background generation for the selected profile. Only the stock index and
//! resolved layer data survive a request. No archive handles do.
use super::*;
use crate::installation::integrity::{Version, version as file_version};
use cache::disk::Disk;
use gatekit_session::saves::{shared, slot};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

#[derive(Default)]
pub struct Browser {
    hashes: HashMap<PathBuf, (Version, String)>,
    index: Option<([u8; 32], Portraits)>,
}

fn verify_stock(
    root: &Path,
    data: &Path,
    paths: &[PathBuf],
    check: &(dyn Fn() -> io::Result<()> + Sync),
) -> io::Result<Vec<(String, File)>> {
    use crate::installation::RetailCache;
    let view = crate::appcontainer::Container::reopen(root)?
        .base()
        .join("GameView/Workspace");
    let mut files = Vec::new();
    // An imported library may have no launch receipt yet. Keep its
    // verification local and never modify a running session's view.
    let fallback = !view.join("GateKit/Cache/retail-paks.json").try_exists()?;
    let (mut cache, writable) = if fallback {
        match RetailCache::open(root) {
            Ok(cache) => (cache, true),
            Err(_) => (RetailCache::default(), false),
        }
    } else {
        (RetailCache::read_only(&view)?, false)
    };
    let _route = hold_route(data)?;
    for path in paths {
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or_else(|| io::Error::other("Invalid archive name"))?;
        for i in 0..256 {
            let name = if i == 0 {
                format!("{stem}.pak")
            } else {
                format!("{stem}_{i}.pak")
            };
            if i > 0 && !data.join(&name).try_exists()? {
                break;
            }
            let file = pin(&data.join(&name), false)?;
            files.push((name, file));
        }
    }
    cache.verify_portraits(&files, check)?;
    if writable {
        let _ = cache.save();
    }
    Ok(files)
}

#[derive(Default)]
pub struct Party {
    pub portraits: Vec<Option<RgbaImage>>,
    pub host: Option<usize>,
    pub warnings: Vec<String>,
    pub rendered: usize,
    pub from_disk: bool,
}

impl Party {
    fn fill_missing(&mut self, stock: Vec<Option<RgbaImage>>) {
        for (position, icon) in stock.into_iter().enumerate() {
            if let Some(icon) = icon {
                if self.portraits.len() <= position {
                    self.portraits.resize_with(position + 1, || None);
                }
                self.portraits[position].get_or_insert(icon);
            }
        }
    }

    fn insert(&mut self, order: usize, l: &Layer) {
        if order >= self.portraits.len() {
            self.portraits.resize_with(order + 1, || None)
        }
        self.portraits[order] = Some(l.portrait.image.clone());
    }
}

fn inputs(root: &Path, vanilla: bool) -> io::Result<Vec<PathBuf>> {
    let packages = if vanilla {
        Vec::new()
    } else {
        crate::packages::catalog(
            &root.join("GateKitMods"),
            &root.join("GateKit/Player"),
            gatekit_session::BUILD,
        )?
        .packages
    };
    let mut paths = Vec::new();
    for item in crate::content::portrait_inputs(root, &packages)? {
        let path = item.path;
        if path.is_dir() {
            return Err(io::Error::other(
                "Loose Data overrides cannot be verified for portraits",
            ));
        }
        let path = within(root, &path)?;
        if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("gkm"))
        {
            use std::io::Read;
            let mut magic = [0; 4];
            pin(&path, false)?.read_exact(&mut magic)?;
            if magic == *b"PK\x03\x04" {
                continue;
            }
        }
        paths.push(path);
    }
    Ok(paths)
}

fn revision(path: &Path) -> io::Result<[u8; 32]> {
    let mut file = shared(path)?;
    Ok(archive_digest(&mut file)?.into())
}

impl Browser {
    pub fn party(
        &mut self,
        root: &Path,
        vanilla: bool,
        name: &str,
        version: &str,
        check: &(dyn Fn() -> io::Result<()> + Sync),
    ) -> io::Result<Party> {
        let result = self.reconstruct(root, vanilla, name, version, check);
        check()?;
        if let Err(error) = &result
            && matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            )
        {
            return result;
        }
        if let Ok(party) = &result
            && (party.from_disk
                || (!party.portraits.is_empty() && party.portraits.iter().all(Option::is_some)))
        {
            return result;
        }
        // Never promote a stock icon to host on the strength of its position.
        // Reopen the exact revision even when verification of a PAK failed.
        let mut party = result.unwrap_or_else(|error| Party {
            warnings: vec![error.to_string()],
            ..Party::default()
        });
        let icons = crate::content::portraits::stock_party(root, name, version, &party.portraits)?;
        check()?;
        party.fill_missing(icons);
        Ok(party)
    }

    fn reconstruct(
        &mut self,
        root: &Path,
        vanilla: bool,
        name: &str,
        version: &str,
        check: &(dyn Fn() -> io::Result<()> + Sync),
    ) -> io::Result<Party> {
        let root = resolve(root)?;
        let _held = hold_route(&root)?;
        check()?;
        let ac = crate::appcontainer::Container::reopen(&root)?;
        let story = resolve(&ac.player().join("PlayerProfiles/Public/Savegames/Story"))?;
        let folder = slot(&story, name)?;
        let mut snapshot = saves::Snapshot::open(&folder)?;
        if snapshot.version != version {
            return Err(io::Error::other("Save changed since selection"));
        }
        let digest = revision(&snapshot.path)?;
        let data = resolve(&crate::appcontainer::shared_source(&root)?.join("Data"))?;
        let paths = Catalog::stock_paths(&data)?;
        let _stock = verify_stock(&root, &data, &paths, check)?;
        let mods = inputs(&root, vanilla)?;
        let disk = Disk::open(&root).ok();
        let mut pending = Vec::new();
        let mut packs = Vec::new();
        let mut hashes = HashMap::new();
        let mut h = Sha256::new();
        h.update(cache::renderer_digest());
        serde_json::to_writer(&mut h, &paths)?;
        for path in &mods {
            check()?;
            let pak = bank::Pack::open_with(path, true, |part| {
                let file = pin(part, false)?;
                let Ok(stamp) = file_version(&file, "") else {
                    return crate::installation::integrity::checked_digest(&file, check);
                };
                let hash = match self.hashes.get(part) {
                    Some((old, hash)) if old == &stamp => hash.clone(),
                    _ => {
                        // Reuse a digest across launches only when the pinned
                        // file identity, journal and change record all match.
                        let mut key =
                            Sha256::new().chain_update(part.as_os_str().as_encoded_bytes());
                        serde_json::to_writer(&mut key, &stamp)?;
                        let key = key.finalize().into();
                        if let Some(hash) = disk.as_ref().and_then(|d| d.part(key)) {
                            hash
                        } else {
                            let hash =
                                crate::installation::integrity::checked_digest(&file, check)?;
                            pending.push((key, hash.clone()));
                            hash
                        }
                    }
                };
                hashes.insert(part.to_owned(), (stamp, hash.clone()));
                Ok(hash)
            })?;
            h.update(pak.identity);
            packs.push(pak);
        }
        self.hashes = hashes;
        let generation: [u8; 32] = h.finalize().into();
        let key = Sha256::new()
            .chain_update(generation)
            .chain_update(digest)
            .finalize()
            .into();
        let confirm = |s: &saves::Snapshot| -> io::Result<()> {
            check()?;
            s.confirm()?;
            if gatekit_session::saves::archive_path(&folder)? != s.path
                || revision(&s.path)? != digest
                || inputs(&root, vanilla)? != mods
                || Catalog::stock_paths(&data)? != paths
                || crate::appcontainer::shared_source(&root)?.join("Data") != data
            {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "Portrait inputs changed",
                ));
            }
            check()
        };
        if let Some(disk) = &disk
            && !pending.is_empty()
        {
            check()?;
            for (key, hash) in pending {
                let _ = disk.store_part(key, &hash, check);
            }
            let _ = disk.trim(u64::MAX);
        }
        if let Some((receipt, layers)) = disk.as_ref().and_then(|d| d.load(key)) {
            confirm(&snapshot)?;
            let mut result = Party {
                host: receipt.host,
                warnings: receipt.warnings,
                from_disk: true,
                ..Default::default()
            };
            for ((order, _, _), layer) in receipt.layers.iter().zip(layers) {
                result.insert(*order, &layer)
            }
            return Ok(result);
        }
        let save = save::read(&mut snapshot.archive)?;
        snapshot.confirm()?;
        check()?;
        let mut index = if let Some((old, mut index)) = self.index.take()
            && generation == old
            && index.profile == root
        {
            // The verified depot files and ordered mod digests still match.
            // Restore handles in index order only for the duration of rendering.
            index.bank.packs = Catalog::open_stock(&data, check)?;
            index.bank.packs.extend(packs);
            index
        } else {
            Portraits::indexed(
                root.clone(),
                // The request already holds the route. An idle index must
                // allow the CLI to move the profile.
                Vec::new(),
                Catalog::with_packs(&data, packs, check)?,
            )?
        };
        let result = index.render_party(save, disk.as_ref(), key, || confirm(&snapshot), check);
        index.bank.packs.clear();
        self.index = Some((generation, index));
        result
    }
}

impl Portraits {
    fn render_party(
        &mut self,
        save: save::Save,
        disk: Option<&Disk>,
        key: [u8; 32],
        confirm: impl Fn() -> io::Result<()>,
        check: &(dyn Fn() -> io::Result<()> + Sync),
    ) -> io::Result<Party> {
        let mut result = Party::default();
        let mut layers = Vec::new();
        for (id, v) in &save.modules {
            if !self.bank.matches_module(id, v) {
                result
                    .warnings
                    .push(format!("Missing or changed module {id}"));
            }
        }
        for batch in save.members.chunks(4) {
            check()?;
            std::thread::scope(|scope| -> io::Result<()> {
                let jobs = batch
                    .iter()
                    .map(|m| {
                        (
                            m["order"].as_u64().unwrap() as usize,
                            scope.spawn(|| self.member(m, disk, check)),
                        )
                    })
                    .collect::<Vec<_>>();
                for (order, job) in jobs {
                    let (member, layer) = job
                        .join()
                        .map_err(|_| io::Error::other("Portrait worker failed"))?;
                    if save.host.as_ref() == Some(&member.guid) {
                        result.host = Some(order)
                    }
                    if let Some(layer) = layer {
                        result.rendered += usize::from(!member.reused);
                        result.insert(order, &layer);
                        layers.push((order, layer));
                    } else {
                        result.portraits.resize_with(order + 1, || None);
                        if let Some(reason) = member.unavailable {
                            result.warnings.push(format!("{}: {reason}", member.guid))
                        }
                    }
                }
                Ok(())
            })?;
        }
        confirm()?;
        for (_, layer) in &layers {
            self.layers.retain(layer)
        }
        if let Some(disk) = disk {
            let complete = layers.len() == save.members.len();
            let _ = disk.store(
                complete.then_some(key),
                &layers,
                result.host,
                result.warnings.clone(),
                check,
                &confirm,
            );
            let _ = disk.trim(u64::MAX);
        }
        confirm()?;
        Ok(result)
    }
}

#[test]
fn stock_icons_fill_only_their_own_gaps_without_guessing_a_host() {
    let portrait = RgbaImage::new(256, 256);
    let icon = RgbaImage::new(128, 128);
    let mut party = Party {
        portraits: vec![Some(portrait.clone()), None],
        ..Party::default()
    };
    party.fill_missing(vec![Some(icon.clone()), None, Some(icon.clone())]);
    assert_eq!(party.portraits, [Some(portrait), None, Some(icon)]);
    assert_eq!(party.host, None);
}
