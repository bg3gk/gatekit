//! Request artwork only as GPUI visits visible rows. A list index is unstable
//! across inserts, reordering and quicksave replacement, including active games.
use super::*;
use gatekit_manager::{SaveArtwork, SaveImage};
use std::collections::VecDeque;

const LIMIT: usize = 96;
const BYTES: usize = 32 << 20;
const WORKERS: usize = 2;

#[derive(Clone, PartialEq, Eq, Hash)]
enum ModImage {
    Icon,
    Strip,
    Preview,
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Source {
    Mod {
        root: PathBuf,
        file: PathBuf,
        member: Option<String>,
        format: ModImage,
        version: String,
    },
    Save {
        root: PathBuf,
        kind: SaveImage,
        slots: Vec<(String, String)>,
    },
}

impl Source {
    fn read(&self, cancelled: &Cancellation) -> SaveArtwork {
        let mut result = SaveArtwork::default();
        if cancelled.is_cancelled() {
            return result;
        }
        match self {
            Self::Mod {
                root,
                file,
                member,
                format,
                ..
            } => {
                result.image = match format {
                    ModImage::Preview => gatekit_manager::mod_banner(root, file, member.as_deref())
                        .ok()
                        .flatten(),
                    _ => gatekit_manager::mod_artwork(
                        root,
                        file,
                        member.as_deref(),
                        matches!(format, ModImage::Strip),
                    )
                    .ok(),
                };
            }
            Self::Save { root, kind, slots } => {
                for (slot, version) in slots {
                    if cancelled.is_cancelled() {
                        break;
                    }
                    if let Ok(mut art) = gatekit_manager::save_artwork(root, slot, version, *kind) {
                        if *kind != SaveImage::Avatar {
                            return art;
                        }
                        result.uses_resources |= art.uses_resources;
                        if let Some(Some(mut avatar)) = art.party.pop() {
                            let width = avatar.width() as f32;
                            for (x, _, p) in avatar.enumerate_pixels_mut() {
                                let t = (x as f32 / (width * 0.7)).min(1.);
                                p[3] = (p[3] as f32 * t * t * (3. - 2. * t)) as u8;
                            }
                            result.image = Some(avatar);
                            break;
                        }
                    }
                }
            }
        }
        result
    }
}

#[derive(Clone, Default)]
pub struct Pictures {
    pub image: Option<Arc<RenderImage>>,
    pub party: Vec<Option<Arc<RenderImage>>>,
    pub summoners: std::collections::BTreeMap<usize, usize>,
    bytes: usize,
    uses_resources: bool,
    stale: bool,
}

impl Pictures {
    fn render(art: SaveArtwork) -> Self {
        let mut bytes = 0;
        let mut image = |mut pixels: image::RgbaImage| {
            bytes += pixels.len();
            for p in pixels.pixels_mut() {
                p.0.swap(0, 2)
            }
            Arc::new(RenderImage::new([image::Frame::new(pixels)]))
        };
        let main = art.image.map(&mut image);
        // GPUI clips child images to the rectangular content bounds even if
        // their parent has a rounded border. Mask the source before upload.
        let party = art
            .party
            .into_iter()
            .map(|p| {
                p.map(|mut icon| {
                    let radius = icon.width() as f32 * 0.5;
                    for (x, y, p) in icon.enumerate_pixels_mut() {
                        let distance = (x as f32 + 0.5 - radius).hypot(y as f32 + 0.5 - radius);
                        p[3] = (p[3] as f32 * (radius + 0.5 - distance).clamp(0., 1.)) as u8;
                    }
                    image(icon)
                })
            })
            .collect();
        Self {
            image: main,
            party,
            summoners: art.summoners,
            bytes,
            uses_resources: art.uses_resources,
            stale: false,
        }
    }
    fn release(self, cx: &mut App) {
        for image in self
            .image
            .into_iter()
            .chain(self.party.into_iter().flatten())
        {
            cx.drop_image(image, None)
        }
    }
}

#[derive(Default)]
pub struct Cache {
    recent: VecDeque<(Source, Pictures)>,
    loading: HashSet<Source>,
    bytes: usize,
    in_flight: usize,
    epoch: u64,
}

impl Cache {
    pub fn clear(&mut self, cx: &mut App) {
        self.epoch = self.epoch.wrapping_add(1);
        self.loading.clear();
        self.bytes = 0;
        for (_, images) in self.recent.drain(..) {
            images.release(cx)
        }
    }

    pub fn loading(&self) -> bool {
        self.in_flight != 0
    }

    // Keep displayed images until their replacement arrives. New work is
    // requested only as the view visits a stale entry, once per notice.
    pub fn invalidate_portraits(&mut self) {
        for (_, pictures) in &mut self.recent {
            pictures.stale |= pictures.uses_resources;
        }
    }

    fn take(&mut self, source: &Source) -> Option<(Source, Pictures)> {
        let index = self.recent.iter().position(|(key, _)| key == source)?;
        self.recent.remove(index)
    }
}

impl Desktop {
    fn artwork(&mut self, source: Source, cx: &mut Context<Self>) -> Option<Pictures> {
        let mut previous = None;
        if let Some(entry) = self.artwork.take(&source) {
            let image = entry.1.clone();
            self.artwork.recent.push_back(entry);
            if !image.stale {
                return Some(image);
            }
            previous = Some(image);
        }
        if self.request.is_cancelled()
            || self.artwork.in_flight >= WORKERS
            || !self.artwork.loading.insert(source.clone())
        {
            return previous;
        }
        self.artwork.in_flight += 1;
        if self.artwork.in_flight == 1 {
            cx.notify()
        }
        let request = self.request.clone();
        let cancelled = request.clone();
        let epoch = self.artwork.epoch;
        let task = cx.background_executor().spawn(async move {
            let art = source.read(&cancelled);
            (source, Pictures::render(art))
        });
        cx.spawn(async move |this, cx| {
            let (source, images) = task.await;
            let _ = this.update(cx, |s, cx| {
                let cache = &mut s.artwork;
                cache.in_flight -= 1;
                cx.notify();
                if cache.epoch != epoch {
                    return;
                }
                cache.loading.remove(&source);
                if request.is_cancelled() || !Arc::ptr_eq(&request, &s.request) {
                    return;
                }
                if let Some((_, old)) = cache.take(&source) {
                    cache.bytes -= old.bytes;
                    old.release(cx);
                }
                cache.bytes += images.bytes;
                cache.recent.push_back((source, images));
                while cache.recent.len() > LIMIT || cache.bytes > BYTES {
                    let Some((_, old)) = cache.recent.pop_front() else {
                        break;
                    };
                    cache.bytes -= old.bytes;
                    old.release(cx);
                }
            });
        })
        .detach();
        previous
    }

    fn save_picture(
        &mut self,
        slots: Vec<(String, String)>,
        kind: SaveImage,
        cx: &mut Context<Self>,
    ) -> Option<Pictures> {
        if slots.is_empty() {
            return Some(Pictures::default());
        }
        self.artwork(
            Source::Save {
                root: self.root().into(),
                kind,
                slots,
            },
            cx,
        )
    }

    pub fn selected_artwork(&mut self, cx: &mut Context<Self>) -> Option<Pictures> {
        let slots = slot(self.selected()).into_iter().collect();
        self.save_picture(slots, SaveImage::Preview, cx)
    }

    pub fn mod_preview(&mut self, cx: &mut Context<Self>) -> Option<Arc<RenderImage>> {
        let item = self.selected();
        let (path, version) = if item.b("package") {
            (item.s("banner"), item.s("banner_version"))
        } else {
            (item["artwork"].s("path"), item["artwork"].s("version_key"))
        };
        if path.is_empty() {
            return None;
        }
        let source = Source::Mod {
            root: self.root().into(),
            file: path.into(),
            member: item["banner_member"]
                .as_str()
                .or_else(|| item["artwork"]["member"].as_str())
                .map(str::to_owned),
            format: ModImage::Preview,
            version: version.to_owned(),
        };
        self.artwork(source, cx)?.image
    }

    pub fn campaign_artwork(
        &mut self,
        group: &[usize],
        cx: &mut Context<Self>,
    ) -> Option<Arc<RenderImage>> {
        let slots = group
            .iter()
            .filter_map(|&i| slot(&self.rows()[i]))
            .collect();
        self.save_picture(slots, SaveImage::Avatar, cx)?.image
    }

    pub fn row_artwork(&mut self, i: usize, cx: &mut Context<Self>) -> Option<Arc<RenderImage>> {
        let item = &self.rows()[i];
        let path = match self.page {
            Page::Mods if item.b("package") => item.s("icon"),
            Page::Mods => item["artwork"].s("path"),
            Page::Saves if item.b("preview") => {
                let slots = vec![slot(item)?];
                return self.save_picture(slots, SaveImage::Banner, cx)?.image;
            }
            _ => return None,
        };
        if path.is_empty() {
            return None;
        }
        let source = Source::Mod {
            root: self.root().into(),
            file: path.into(),
            member: item["icon_member"]
                .as_str()
                .or_else(|| item["artwork"]["member"].as_str())
                .map(str::to_owned),
            format: if item.b("package") {
                ModImage::Icon
            } else {
                ModImage::Strip
            },
            version: format!(
                "{}-{}-{}",
                item.s("id"),
                item.s("version"),
                if item.b("package") {
                    item.s("icon_version")
                } else {
                    item["artwork"].s("version_key")
                }
            ),
        };
        self.artwork(source, cx)?.image
    }
}

fn slot(item: &Value) -> Option<(String, String)> {
    let version = item.s("version_key");
    (!version.is_empty()).then(|| (item.s("slot").to_owned(), version.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[core::prelude::v1::test]
    fn only_named_portraits_depend_on_mod_notifications() {
        let source = |kind, version: &str| Source::Save {
            root: PathBuf::from("profile"),
            kind,
            slots: vec![("QuickSave".into(), version.into())],
        };
        let mut cache = Cache::default();
        for (kind, uses_resources) in [
            (SaveImage::Preview, true),
            (SaveImage::Avatar, false),
            (SaveImage::Banner, false),
        ] {
            cache.recent.push_back((
                source(kind, "before"),
                Pictures::render(SaveArtwork {
                    uses_resources,
                    ..Default::default()
                }),
            ));
        }
        cache.invalidate_portraits();
        cache.invalidate_portraits();
        assert_eq!(cache.recent.len(), 3);
        let preview = source(SaveImage::Preview, "before");
        assert!(cache.take(&source(SaveImage::Preview, "after")).is_none());
        assert!(cache.take(&preview).unwrap().1.stale);
        let replacement = Pictures::render(SaveArtwork {
            uses_resources: true,
            ..Default::default()
        });
        cache.recent.push_back((preview, replacement));
        assert!(cache.recent.iter().all(|(_, image)| !image.stale));
    }
}
