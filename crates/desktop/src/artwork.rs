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
                if let Some((slot, version)) = slots.first() {
                    result = gatekit_manager::save_artwork(root, slot, version, *kind)
                        .unwrap_or_default();
                }
            }
        }
        result
    }
}

#[derive(Clone)]
pub struct Portrait {
    pub image: Arc<RenderImage>,
    pub shadow: Arc<RenderImage>,
}

const MASK: u32 = 64;
const PAD: u32 = 24;

impl Portrait {
    pub const SHADOW_MARGIN: f32 = PAD as f32 / MASK as f32;
}

fn silhouette(pixels: &image::RgbaImage) -> image::GrayImage {
    let alpha = image::GrayImage::from_fn(pixels.width(), pixels.height(), |x, y| {
        image::Luma([pixels.get_pixel(x, y)[3]])
    });
    image::imageops::resize(&alpha, MASK, MASK, image::imageops::FilterType::Triangle)
}

fn party_shadow(small: &image::GrayImage) -> image::RgbaImage {
    let side = MASK + 2 * PAD;
    let mut mask = image::GrayImage::new(side, side);
    image::imageops::replace(&mut mask, small, PAD.into(), PAD.into());
    let haze = image::imageops::blur(&mask, 8.);
    let glow = image::imageops::blur(&mask, 2.8);
    image::RgbaImage::from_fn(side, side, |x, y| {
        // Muted light over a wider black shadow, in straight BGRA.
        let dark = (haze[(x, y)][0] as f32 * 1.35).min(255.);
        let light = glow[(x, y)][0] as f32 * 0.42;
        let alpha = light + dark * (1. - light / 255.);
        let weight = light / alpha.max(1.);
        image::Rgba([
            (226. * weight) as u8,
            (221. * weight) as u8,
            (211. * weight) as u8,
            alpha as u8,
        ])
    })
}

fn campaign_avatar(pixels: &image::RgbaImage, mask: &image::GrayImage) -> image::RgbaImage {
    use image::imageops;
    let halo = imageops::resize(
        &imageops::blur(mask, 4.5),
        pixels.width(),
        pixels.height(),
        imageops::FilterType::Triangle,
    );
    let mut avatar = image::RgbaImage::from_fn(pixels.width(), pixels.height(), |x, y| {
        image::Rgba([233, 240, 255, (halo[(x, y)][0] as f32 * 0.48) as u8])
    });
    imageops::overlay(&mut avatar, pixels, 0, 0);
    let fade = avatar.width() as f32 * 0.32;
    for (x, _, p) in avatar.enumerate_pixels_mut() {
        let t = (x as f32 / fade).min(1.);
        p[3] = (p[3] as f32 * t * t * (3. - 2. * t)) as u8;
        p.0.swap(0, 2);
    }
    avatar
}

#[derive(Clone, Default)]
pub struct Pictures {
    pub image: Option<Arc<RenderImage>>,
    pub party: Vec<Option<Portrait>>,
    pub host: Option<usize>,
    pub diagnostic: Option<String>,
    avatar: Option<Arc<RenderImage>>,
    header_only: bool,
    bytes: usize,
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
        Self {
            image: main,
            bytes,
            ..Default::default()
        }
    }

    fn layers(result: io::Result<gatekit_manager::Party>, for_header: bool) -> Self {
        let party = match result {
            Ok(p) => p,
            Err(e) => {
                return Self {
                    diagnostic: Some(e.to_string()),
                    ..Default::default()
                };
            }
        };
        // The worker has already decoded the party. Reuse it on selection,
        // except for oversized parties that can displace the visible list.
        let header_only = for_header && party.portraits.len() > 8;
        let mut out = Self {
            header_only,
            host: party.host,
            diagnostic: (!party.warnings.is_empty()).then(|| party.warnings.join("\n")),
            ..Default::default()
        };
        for (order, source) in party.portraits.into_iter().enumerate() {
            let Some(mut pixels) = source else {
                out.party.push(None);
                continue;
            };
            if header_only && Some(order) != out.host {
                continue;
            }
            let mask = silhouette(&pixels);
            if Some(order) == out.host {
                let avatar = campaign_avatar(&pixels, &mask);
                out.bytes += avatar.len();
                out.avatar = Some(Arc::new(RenderImage::new([image::Frame::new(avatar)])));
            }
            if header_only {
                continue;
            }
            let shadow = party_shadow(&mask);
            for p in pixels.pixels_mut() {
                p.0.swap(0, 2);
            }
            out.bytes += pixels.len() + shadow.len();
            out.party.push(Some(Portrait {
                image: Arc::new(RenderImage::new([image::Frame::new(pixels)])),
                shadow: Arc::new(RenderImage::new([image::Frame::new(shadow)])),
            }));
        }
        out
    }
    fn release(self, cx: &mut App) {
        for image in self.image.into_iter().chain(self.avatar).chain(
            self.party
                .into_iter()
                .flatten()
                .flat_map(|p| [p.shadow, p.image]),
        ) {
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
    worker: Arc<gatekit_manager::PortraitWorker>,
    active: Option<(Source, Arc<Cancellation>)>,
}

impl Cache {
    #[cfg(feature = "visual-tests")]
    pub fn portrait_pending(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|(_, token)| !token.is_cancelled())
    }

    pub fn clear(&mut self, cx: &mut App) {
        let old = self.retire(cx);
        cx.background_executor()
            .spawn(async move { drop(old.release()) })
            .detach();
        self.epoch = self.epoch.wrapping_add(1);
        self.loading.clear();
        self.bytes = 0;
        for (_, images) in self.recent.drain(..) {
            images.release(cx)
        }
    }

    pub fn loading(&self) -> bool {
        self.in_flight != 0 || self.active.is_some()
    }

    pub fn retire(&mut self, cx: &mut App) -> Arc<gatekit_manager::PortraitWorker> {
        self.saves_changed(cx);
        self.worker.clone()
    }

    pub fn saves_changed(&mut self, cx: &mut App) {
        if let Some((_, token)) = &self.active {
            token.cancel()
        }
        self.epoch = self.epoch.wrapping_add(1);
        self.loading.clear();
        let mut keep = VecDeque::new();
        for (key, pictures) in self.recent.drain(..) {
            if matches!(key, Source::Save { .. }) {
                self.bytes -= pictures.bytes;
                pictures.release(cx);
            } else {
                keep.push_back((key, pictures))
            }
        }
        self.recent = keep;
    }

    fn put(&mut self, source: Source, images: Pictures, cx: &mut App) {
        if let Some((_, old)) = self.take(&source) {
            self.bytes -= old.bytes;
            old.release(cx);
        }
        // Under pressure, drop older party layers before evicting their
        // visible header. Selecting a demoted entry requests its layers.
        if self.bytes + images.bytes > BYTES {
            for (_, old) in &mut self.recent {
                if self.bytes + images.bytes <= BYTES {
                    break;
                }
                if old.header_only || old.party.is_empty() || old.bytes == 0 {
                    continue;
                }
                // An ambiguous host is also a completed header lookup.
                self.bytes -= old.bytes;
                old.bytes = old
                    .avatar
                    .as_ref()
                    .and_then(|a| a.as_bytes(0))
                    .map_or(0, |p| p.len());
                self.bytes += old.bytes;
                old.header_only = true;
                for portrait in old.party.drain(..).flatten() {
                    cx.drop_image(portrait.shadow, None);
                    cx.drop_image(portrait.image, None);
                }
            }
        }
        self.bytes += images.bytes;
        self.recent.push_back((source, images));
        while self.recent.len() > LIMIT || self.bytes > BYTES {
            let Some((_, old)) = self.recent.pop_front() else {
                break;
            };
            self.bytes -= old.bytes;
            old.release(cx);
        }
    }
    fn take(&mut self, source: &Source) -> Option<(Source, Pictures)> {
        let index = self.recent.iter().position(|(key, _)| key == source)?;
        self.recent.remove(index)
    }
}

impl Desktop {
    fn artwork(&mut self, source: Source, cx: &mut Context<Self>) -> Option<Pictures> {
        if let Some(entry) = self.artwork.take(&source) {
            let image = entry.1.clone();
            self.artwork.recent.push_back(entry);
            return Some(image);
        }
        if self.busy.is_some()
            || self.artwork.in_flight >= WORKERS
            || !self.artwork.loading.insert(source.clone())
        {
            return None;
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
                cache.put(source, images, cx);
            });
        })
        .detach();
        None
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
        let selected = slot(self.selected())?;
        let background = self.save_picture(vec![selected.clone()], SaveImage::Background, cx);
        let layers = self.portraits(selected, true, cx);
        if background.is_none() && layers.is_none() {
            return None;
        }
        let mut pictures = layers.unwrap_or_default();
        pictures.image = background.and_then(|p| p.image);
        Some(pictures)
    }

    fn portraits(
        &mut self,
        selected: (String, String),
        priority: bool,
        cx: &mut Context<Self>,
    ) -> Option<Pictures> {
        let root = PathBuf::from(self.root());
        let id = self.profile_id.clone();
        let source = Source::Save {
            root: root.clone(),
            kind: SaveImage::Avatar,
            slots: vec![selected.clone()],
        };
        if let Some(entry) = self.artwork.take(&source) {
            let pictures = entry.1.clone();
            self.artwork.recent.push_back(entry);
            if !priority || !pictures.header_only {
                return Some(pictures);
            }
        }
        if self.busy.is_some() || self.reading.is_some() {
            return None;
        }
        if let Some((current, token)) = &self.artwork.active {
            if priority && *current != source {
                token.cancel()
            }
            return None;
        }
        let token = Arc::new(Cancellation::default());
        let worker = self.artwork.worker.clone();
        self.artwork.active = Some((source.clone(), token.clone()));
        let task = cx.background_executor().spawn(async move {
            let result = worker.party(&root, &id, &selected.0, &selected.1, &token);
            #[cfg(feature = "visual-tests")]
            if let Ok(p) = &result {
                eprintln!(
                    "portrait slot={} rendered={} disk={}",
                    selected.0, p.rendered, p.from_disk
                );
            }
            (id, token, Pictures::layers(result, !priority))
        });
        cx.spawn(async move |this, cx| {
            let (id, token, pictures) = task.await;
            let _ = this.update(cx, |s, cx| {
                s.artwork.active = None;
                if !token.is_cancelled() && s.profile_id == id {
                    s.artwork.put(source, pictures, cx);
                }
                cx.notify();
            });
        })
        .detach();
        None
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
        let newest = group.iter().find_map(|&i| slot(&self.rows()[i]))?;
        if let Some(current) = slot(self.selected())
            && current != newest
        {
            self.portraits(current, true, cx);
        }
        self.portraits(newest, false, cx)?.avatar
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
    #[cfg(feature = "visual-tests")]
    use super::{BYTES, Cache, PathBuf, SaveImage, Source, TestAppContext};
    use super::{Pictures, campaign_avatar, silhouette};

    #[cfg(feature = "visual-tests")]
    #[gpui::test]
    fn memory_pressure_preserves_headers_without_a_known_host(cx: &mut TestAppContext) {
        let pictures = Pictures::layers(
            Ok(gatekit_manager::Party {
                portraits: vec![Some(image::RgbaImage::new(256, 256)); 8],
                ..Default::default()
            }),
            true,
        );
        let mut cache = Cache::default();
        let count = BYTES / pictures.bytes + 1;
        cx.update(|cx| {
            for i in 0..count {
                let source = Source::Save {
                    root: PathBuf::new(),
                    kind: SaveImage::Avatar,
                    slots: vec![(i.to_string(), "revision".into())],
                };
                cache.put(source, pictures.clone(), cx);
            }
        });
        assert_eq!(cache.recent.len(), count);
        let first = &cache.recent.front().unwrap().1;
        assert!(first.header_only && first.avatar.is_none() && first.party.is_empty());
        assert_eq!(cache.bytes, (count - 1) * pictures.bytes);
    }

    #[core::prelude::v1::test]
    fn shadow_extends_beyond_the_silhouette_without_fading_the_bottom() {
        let pixels = image::RgbaImage::from_fn(256, 256, |x, y| {
            image::Rgba([5, 4, 3, if x >= 64 && y >= 64 { 255 } else { 0 }])
        });
        let pictures = Pictures::layers(
            Ok(gatekit_manager::Party {
                portraits: vec![Some(pixels)],
                ..Default::default()
            }),
            false,
        );
        let portrait = pictures.party[0].as_ref().unwrap();
        let image = portrait.image.as_bytes(0).unwrap();
        assert_eq!(&image[image.len() - 4..], &[3, 4, 5, 255]);
        let shadow = portrait.shadow.as_bytes(0).unwrap();
        let alpha = |x: usize| shadow[(56 * 112 + x) * 4 + 3];
        assert_eq!(alpha(0), 0);
        assert!(shadow[(56 * 112 + 39) * 4] > 0);
        assert_eq!(shadow[(56 * 112 + 28) * 4], 0);
        assert!(alpha(39) > alpha(28) && alpha(28) > 0);
        assert!(alpha(89) > 128 && alpha(89) > alpha(100) && alpha(100) > 0);
    }

    #[core::prelude::v1::test]
    fn campaign_glow_follows_the_head_and_preserves_opaque_skin() {
        let pixels = image::RgbaImage::from_fn(256, 256, |x, y| {
            image::Rgba([
                90,
                60,
                45,
                if (90..165).contains(&x) && (35..160).contains(&y) {
                    255
                } else {
                    0
                },
            ])
        });
        let avatar = campaign_avatar(&pixels, &silhouette(&pixels));
        assert_eq!(avatar[(128, 100)].0, [45, 60, 90, 255]);
        assert_eq!(avatar[(255, 100)][3], 0);
        assert!(avatar[(170, 100)][3] > avatar[(190, 100)][3]);
        assert!(avatar[(170, 100)][3] < 80);
    }

    #[core::prelude::v1::test]
    fn host_follows_snapshot_order_across_gaps() {
        let layer = || {
            Some(image::RgbaImage::from_pixel(
                256,
                256,
                image::Rgba([5, 4, 3, 255]),
            ))
        };
        let build = |host| {
            Pictures::layers(
                Ok(gatekit_manager::Party {
                    portraits: vec![layer(), None, layer()],
                    host,
                    ..Default::default()
                }),
                false,
            )
        };
        let party = build(Some(2));
        assert!(party.party[1].is_none());
        assert!(party.avatar.is_some());
        assert!(build(None).avatar.is_none());
        assert!(build(Some(1)).avatar.is_none());
        let warm = Pictures::layers(
            Ok(gatekit_manager::Party {
                host: Some(0),
                portraits: vec![layer(), None, layer()],
                ..Default::default()
            }),
            true,
        );
        assert!(warm.avatar.is_some() && !warm.header_only);
        assert!(warm.party[2].is_some());
        let header = Pictures::layers(
            Ok(gatekit_manager::Party {
                host: Some(0),
                portraits: vec![layer(); 64],
                ..Default::default()
            }),
            true,
        );
        assert!(header.avatar.is_some() && header.party.is_empty());
        assert_eq!(header.bytes, 256 * 256 * 4);
    }
}
