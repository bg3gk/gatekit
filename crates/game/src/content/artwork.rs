//! Discover only explicit module artwork. Archive names stay inside the bounded reader.
use super::*;
use image::{ImageReader, RgbaImage, imageops::FilterType};
use std::io::Read;

#[derive(Debug, Clone, serde::Serialize)]
pub(super) struct Artwork {
    pub path: PathBuf,
    pub version_key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub member: Option<String>,
}

pub fn version(path: &Path) -> Option<String> {
    use std::os::windows::fs::MetadataExt;
    let meta = checked(path).ok()?;
    Some(format!(
        "{:x}.{:x}.{:x}",
        meta.creation_time(),
        meta.last_write_time(),
        meta.len()
    ))
}

fn rank(file: &str) -> Option<usize> {
    let (name, ext) = file.rsplit_once('.')?;
    let name = ["banner", "art/banner", "thumbnail", "preview"]
        .iter()
        .position(|n| name.eq_ignore_ascii_case(n))?;
    let format = ["webp", "png", "jpg", "jpeg"]
        .iter()
        .position(|e| ext.eq_ignore_ascii_case(e))?;
    Some(name * 4 + format)
}

pub(super) fn packed(
    archive: &archive::Archive,
    path: &Path,
    meta: &str,
    module: &str,
) -> Option<Artwork> {
    let prefix = meta.rsplit_once('/')?.0;
    let logo = format!("ScriptExtender/Lua/ui/{module}.png");
    let (_, member) = archive
        .names()
        .filter_map(|name| {
            let (folder, file) = name.split_at_checked(prefix.len())?;
            if !folder.eq_ignore_ascii_case(prefix) {
                return None;
            }
            let file = file.strip_prefix('/')?;
            let score =
                rank(file).or_else(|| file.eq_ignore_ascii_case(&logo).then_some(usize::MAX))?;
            Some((score, name))
        })
        .min()?;
    Some(Artwork {
        path: path.to_owned(),
        version_key: version(path)?,
        member: Some(member.to_owned()),
    })
}

pub(super) fn loose(dir: &Path, files: &[String]) -> Option<Artwork> {
    let (_, file) = files
        .iter()
        .filter_map(|file| {
            let mut parts = file.splitn(4, '/');
            if !parts.next()?.eq_ignore_ascii_case("Data")
                || !parts.next()?.eq_ignore_ascii_case("Mods")
            {
                return None;
            }
            parts.next()?;
            Some((rank(parts.next()?)?, file))
        })
        .min()?;
    Some(Artwork {
        path: dir.join(file),
        version_key: version(&dir.join(file))?,
        member: None,
    })
}

/// Return a thumbnail for a visible library row. Read only the selected profile
/// and release the file before decoding. No source asset or generated file is deployed.
pub fn mod_artwork(
    root: &Path,
    file: &Path,
    member: Option<&str>,
    banner: bool,
) -> io::Result<RgbaImage> {
    let image = read_artwork(root, file, member)?;
    if banner {
        Ok(fade(image, 256, 96))
    } else {
        Ok(crop(image, 72, 72))
    }
}

/// Read a detail banner directly from its source, preserving aspect ratio.
/// A square or portrait logo stays in the list instead of being cropped to a strip.
pub fn mod_banner(root: &Path, file: &Path, member: Option<&str>) -> io::Result<Option<RgbaImage>> {
    let image = read_artwork(root, file, member)?;
    if image.width() * 4 < image.height() * 5 {
        return Ok(None);
    }
    Ok(Some(
        image
            .thumbnail(image.width().min(1280), image.height().min(720))
            .into_rgba8(),
    ))
}

fn read_artwork(root: &Path, file: &Path, member: Option<&str>) -> io::Result<image::DynamicImage> {
    let data = {
        let canonical = profile::resolve(root)?;
        if !file.starts_with(root) && !file.starts_with(&canonical) {
            return Err(fail("Mod artwork outside this profile"));
        }
        let _route = crate::player::hold_route(
            file.parent()
                .ok_or_else(|| fail("Missing artwork folder"))?,
        )?;
        let path = profile::resolve(file)?;
        if !path.starts_with(canonical) {
            return Err(fail("Mod artwork outside this profile"));
        }
        let file = crate::profile_shot::pin(&path, false)?;
        crate::validate_private_handle(&file, &path)?;
        if let Some(member) = member {
            if path
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("gkm"))
            {
                let mut source = gatekit_session::packages::source::Source::open(&path)?;
                let manifest = gatekit_session::packages::validate::manifest(
                    &source.bytes("manifest.toml", 64 << 10)?,
                )?;
                if !manifest
                    .icon
                    .iter()
                    .chain(&manifest.banner)
                    .any(|name| name == member)
                {
                    return Err(fail("Undeclared package artwork"));
                }
                source.bytes(member, archive::MAX as u64)?
            } else {
                archive::Archive::open(&path)?.read(member)?
            }
        } else {
            if file.metadata()?.len() > archive::MAX as u64 {
                return Err(fail("Oversized mod artwork"));
            }
            let mut bytes = Vec::new();
            file.take(archive::MAX as u64).read_to_end(&mut bytes)?;
            bytes
        }
    };
    decode(&data)
}

pub(super) fn decode(data: &[u8]) -> io::Result<image::DynamicImage> {
    let mut reader = ImageReader::new(io::Cursor::new(data)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(64 << 20);
    reader.limits(limits);
    reader.decode().map_err(io::Error::other)
}

pub(super) fn crop(mut image: image::DynamicImage, width: u32, height: u32) -> RgbaImage {
    // Crop first. Scaling a 1 × 4096 input to fill even a small thumbnail
    // would otherwise allocate an intermediate image over a million rows tall.
    let (w, h) = (image.width(), image.height());
    let crop_w = w.min((h * width / height).max(1));
    let crop_h = h.min((w * height / width).max(1));
    if crop_w != w || crop_h != h {
        image = image.crop_imm((w - crop_w) / 2, (h - crop_h) / 2, crop_w, crop_h);
    }
    image
        .resize_exact(width, height, FilterType::Triangle)
        .into_rgba8()
}
pub(super) fn fade(image: image::DynamicImage, width: u32, height: u32) -> RgbaImage {
    let mut image = crop(image, width, height);
    for (x, _, pixel) in image.enumerate_pixels_mut() {
        // Fade the alpha channel itself, so hover and selection colors show through.
        let t = x as f32 / (width - 1) as f32;
        pixel[3] = (pixel[3] as f32 * t * t * (3. - 2. * t)) as u8;
    }
    image
}

#[test]
#[ignore = "Set GATEKIT_TEST_ART_PAKS to a path list of local PAKs"]
fn inspect_module_artwork() -> io::Result<()> {
    let paths = std::env::var_os("GATEKIT_TEST_ART_PAKS").expect("Select local PAKs");
    for path in std::env::split_paths(&paths) {
        let archive = archive::Archive::open(&profile::resolve(&path)?)?;
        let images = archive
            .names()
            .filter(|name| {
                ["png", "jpg", "jpeg", "webp", "dds", "json"]
                    .iter()
                    .any(|ext| extension(Path::new(name), ext))
            })
            .take(12)
            .collect::<Vec<_>>();
        println!("{:?}: {images:?}", path.file_name());
        let mut issues = vec![];
        for module in modules::inspect(&path, &mut issues)? {
            println!("{} · {}", module.name, module.folder);
            if let Some(art) = module.artwork {
                let thumb = mod_artwork(
                    path.parent().unwrap(),
                    &art.path,
                    art.member.as_deref(),
                    true,
                )?;
                assert_eq!(thumb.dimensions(), (256, 96));
                println!("{}: {:?}", module.name, art.member);
            }
        }
    }
    Ok(())
}
