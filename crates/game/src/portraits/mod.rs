//! Offline rendering from one save revision and a resolved set of resources.
mod avif;
mod bank;
mod browser;
pub use browser::{Browser, Party};
mod cache;
mod gr2;
mod knit;
mod pose;
mod render;
mod save;
mod scene;
mod stage;
pub(crate) mod texture;
mod tiles;
mod tint;
use bank::{A, Catalog, Item};
use cache::{Assets, Layer, Layers};
use serde_json::Value as V;
type R<T> = Result<T, Box<dyn std::error::Error>>;
const ZERO: &str = "00000000-0000-0000-0000-000000000000";
fn get<'a>(a: &'a A, key: &str) -> &'a str {
    a.get(key).map(String::as_str).unwrap_or_default()
}

use crate::content::{Archive, artwork, saves};
use gatekit_session::{hold_route, pin, resolve, saves::archive_digest, validate_private_handle};
use image::{ImageEncoder, RgbaImage, codecs::png::PngEncoder};
use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

/// One profile and one immutable generation of its ordered asset view.
/// Run indexing and generation on a Manager worker, outside the UI thread.
pub struct Portraits {
    profile: PathBuf,
    _route: Vec<File>,
    bank: Catalog,
    stage: stage::Stage,
    layers: Layers,
    last: Option<Arc<Artwork>>,
}

/// A member without an image retains their position and a diagnostic.
pub struct Member {
    pub guid: String,
    pub owner: u64,
    pub image: Option<Arc<[u8]>>,
    pub unavailable: Option<String>,
    pub preparation: Duration,
    pub rendering: Duration,
    /// This request reused a resolved layer from a previous composition.
    pub reused: bool,
}
/// Images are PNGs except for the unmodified save preview.
pub struct Artwork {
    pub revision: String,
    pub resources: String,
    pub host: Option<String>,
    pub profile: PathBuf,
    pub members: Vec<Member>,
    pub preview: Option<Vec<u8>>,
    pub party: Vec<u8>,
    pub composite: Option<Vec<u8>>,
    pub modules: Vec<(String, String)>,
    /// Missing or changed modules can also replace stock records under existing IDs.
    /// Display a resource mismatch with the reconstruction in that case.
    pub unmatched_modules: Vec<String>,
    pub parsing: Duration,
    pub composition: Duration,
}
impl Artwork {
    pub fn avatar(&self) -> Option<&[u8]> {
        let host = self.host.as_ref()?;
        self.members
            .iter()
            .find(|m| &m.guid == host)?
            .image
            .as_deref()
    }
}

fn png(image: &RgbaImage) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    PngEncoder::new(&mut data)
        .write_image(
            image,
            image.width(),
            image.height(),
            image::ExtendedColorType::Rgba8,
        )
        .map_err(io::Error::other)?;
    Ok(data)
}
fn composite(preview: &[u8], party: &RgbaImage) -> io::Result<Vec<u8>> {
    let src = artwork::decode(preview)?;
    let (w, h) = (src.width(), src.height());
    if w == 0 || h == 0 || h > 8 * w || w > 16 * h {
        return Err(io::Error::other("Invalid preview aspect ratio"));
    }
    let mut bg = src
        .resize_to_fill(720, 204, image::imageops::FilterType::Triangle)
        .into_rgba8();
    for (_, y, p) in bg.enumerate_pixels_mut() {
        for v in &mut p.0[..3] {
            *v = (*v as f32 * (0.76 - 0.32 * (y as f32 / 204.).powi(2))) as u8;
        }
    }
    image::imageops::overlay(&mut bg, party, 0, 0);
    png(&bg)
}

fn within(profile: &Path, path: &Path) -> io::Result<PathBuf> {
    let p = resolve(path)?;
    if !p.starts_with(profile) {
        return Err(io::Error::other("Resource outside selected profile"));
    }
    validate_private_handle(&pin(&p, false)?, &p)?;
    Ok(p)
}

impl Portraits {
    /// Supply the verified installation Data directory and enabled PAKs
    /// from this profile in increasing override priority.
    pub fn open(profile: &Path, data: &Path, mods: &[PathBuf]) -> io::Result<Self> {
        let profile = resolve(profile)?;
        let route = hold_route(&profile)?;
        let mods = mods
            .iter()
            .map(|p| within(&profile, p))
            .collect::<io::Result<Vec<_>>>()?;
        let bank = Catalog::open(data, &mods)?;
        Self::indexed(profile, route, bank)
    }
    fn indexed(profile: PathBuf, route: Vec<File>, bank: Catalog) -> io::Result<Self> {
        let stage = stage::Stage::read(&bank).map_err(|e| io::Error::other(e.to_string()))?;
        Ok(Self {
            profile,
            _route: route,
            bank,
            stage,
            layers: Layers::default(),
            last: None,
        })
    }
    /// Consume the old view so a failed update cannot return stale layers.
    /// Drop the view before replacing a pinned package in place.
    pub fn update(mut self, mods: &[PathBuf]) -> io::Result<Self> {
        let mods = mods
            .iter()
            .map(|p| within(&self.profile, p))
            .collect::<io::Result<Vec<_>>>()?;
        self.last = None;
        self.bank.refresh(&mods)?;
        self.stage = stage::Stage::read(&self.bank).map_err(|e| io::Error::other(e.to_string()))?;
        Ok(self)
    }
    pub fn clear(&mut self) {
        self.last = None;
        self.layers = Layers::default();
    }
    pub fn index_bytes(&self) -> (usize, usize) {
        self.bank.index_bytes()
    }
    pub fn diagnostics(&self) -> &[String] {
        &self.bank.skipped
    }
    pub fn generate(&mut self, path: &Path) -> io::Result<Arc<Artwork>> {
        let start = Instant::now();
        let path = within(&self.profile, path)?;
        let _held = hold_route(
            path.parent()
                .ok_or_else(|| io::Error::other("Missing save folder"))?,
        )?;
        let mut file = pin(&path, false)?;
        validate_private_handle(&file, &path)?;
        let revision = format!("{:x}", archive_digest(&mut file)?);
        if let Some(art) = &self.last
            && art.revision == revision
        {
            return Ok(art.clone());
        }
        std::io::Seek::rewind(&mut file)?;
        let mut archive = Archive::from_file(file)?;
        let preview = saves::thumb(&archive).and_then(|p| archive.read(&p).ok());
        let save = save::read(&mut archive)?;
        let parsing = start.elapsed();
        let mut results = Vec::new();
        for batch in save.members.chunks(4) {
            std::thread::scope(|scope| {
                let jobs = batch
                    .iter()
                    .map(|m| scope.spawn(|| self.member(m, None)))
                    .collect::<Vec<_>>();
                for job in jobs {
                    let (mut member, layer) = job
                        .join()
                        .map_err(|_| io::Error::other("Portrait worker failed"))?;
                    if let Some(p) = &layer {
                        member.image = Some(png(&p.portrait.image)?.into());
                    }
                    results.push((member, layer));
                }
                Ok::<_, io::Error>(())
            })?;
        }
        let finish = Instant::now();
        for (_, layer) in &results {
            if let Some(layer) = layer {
                self.layers.retain(layer);
            }
        }
        let present = results
            .iter()
            .filter_map(|(m, p)| p.as_ref().map(|p| (m, &p.portrait)))
            .collect::<Vec<_>>();
        let avatar = present
            .iter()
            .position(|(m, _)| Some(&m.guid) == save.host.as_ref());
        let party = render::compose(&present.iter().map(|(_, p)| *p).collect::<Vec<_>>(), avatar);
        let composite = preview.as_deref().and_then(|p| composite(p, &party).ok());
        let unmatched_modules = save
            .modules
            .iter()
            .filter(|(id, v)| {
                !self.bank.modules.iter().any(|row| {
                    row["id"]
                        .as_str()
                        .is_some_and(|s| s.eq_ignore_ascii_case(id))
                        && row["version"] == *v
                })
            })
            .map(|(id, _)| id.clone())
            .collect();
        let art = Arc::new(Artwork {
            profile: self.profile.clone(),
            unmatched_modules,
            revision,
            resources: self.bank.digest().to_owned(),
            host: save.host,
            members: results.into_iter().map(|(m, _)| m).collect(),
            preview,
            party: png(&party)?,
            composite,
            modules: save.modules,
            parsing,
            composition: finish.elapsed(),
        });
        self.last = Some(art.clone());
        Ok(art)
    }
    fn member(&self, m: &V, disk: Option<&cache::disk::Disk>) -> (Member, Option<Arc<Layer>>) {
        let start = Instant::now();
        let mut member = Member {
            guid: m["guid"].as_str().unwrap_or_default().to_owned(),
            owner: m["owner"].as_u64().unwrap_or_default(),
            unavailable: None,
            image: None,
            preparation: Duration::ZERO,
            rendering: Duration::ZERO,
            reused: false,
        };
        let mut prepared = None;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> R<_> {
            let mut m = m.clone();
            save::enrich(&mut m, &self.bank)?;
            let key = cache::appearance(&m, &self.stage)?;
            if let Some(layer) = self
                .layers
                .find(key, &self.bank)
                .or_else(|| disk?.find(key, &self.bank))
            {
                member.reused = true;
                return Ok(layer);
            }
            let assets = self.bank.assets();
            let input = scene::build(&assets, &self.stage, &m)?;
            prepared = Some(Instant::now());
            let portrait = render::portrait(input)?;
            Layer::new(key, assets, portrait)
        }));
        member.preparation = prepared.unwrap_or_else(Instant::now) - start;
        member.rendering = prepared.map_or(Duration::ZERO, |t| t.elapsed());
        match result {
            Ok(Ok(p)) => (member, Some(p)),
            error => {
                member.unavailable = Some(
                    error
                        .ok()
                        .and_then(Result::err)
                        .map_or_else(|| "Unsupported asset structure".into(), |e| e.to_string()),
                );
                (member, None)
            }
        }
    }
}
