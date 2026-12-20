//! Optional comparison against a local game capture. Never bundle retail pixels.
use super::*;
use image::{
    GrayImage,
    imageops::{FilterType, resize},
};

#[derive(Default, Clone, Copy)]
struct Stats {
    n: f64,
    x: f64,
    y: f64,
    xx: f64,
    yy: f64,
    xy: f64,
}

impl Stats {
    fn append(&mut self, x: u8, y: u8) {
        let (x, y) = (x as f64, y as f64);
        self.n += 1.;
        self.x += x;
        self.y += y;
        self.xx += x * x;
        self.xy += x * y;
        self.yy += y * y;
    }

    fn correlation(&self) -> f64 {
        (self.n * self.xy - self.x * self.y)
            / ((self.n * self.xx - self.x * self.x) * (self.n * self.yy - self.y * self.y)).sqrt()
    }
}

// Position and scale come from the HUD frame. Account for subpixel rounding
// and border thickness without fitting to the pixels used for validation.
fn fit(frame: &GrayImage, icon: &GrayImage, [cx, cy, side]: [i32; 3]) -> (f64, f64, i32, i32, i32) {
    assert!((16..=400).contains(&side));
    let mut best = (-1., -1., 0, 0, 0);
    let radius = side * 29 / 100;
    let mut samples = Vec::new();
    // Odd stride keeps the two checkerboard halves disjoint at every scale.
    let step = (side as usize / 48) | 1;
    for y in (-radius..=radius * 2 / 3).step_by(step) {
        for x in (-radius..=radius).step_by(step) {
            let pixel = frame[((cx + x) as u32, (cy + y) as u32)][0];
            samples.push((x, y, pixel));
        }
    }
    for d in (side - side / 5..=side + side / 5).step_by((side as usize / 48).max(1)) {
        let candidate = resize(icon, d as u32, d as u32, FilterType::Triangle).into_raw();
        let delta = (d / 2 - radius - 1).clamp(1, 3);
        for dy in -delta..=delta {
            for dx in -delta..=delta {
                let mut s = [Stats::default(); 2];
                for &(x, y, pixel) in &samples {
                    let ix = (y + d / 2 - dy) * d + x + d / 2 - dx;
                    s[((x + y) & 1) as usize].append(pixel, candidate[ix as usize]);
                }
                let score = s[0].correlation();
                if score > best.0 {
                    best = (score, s[1].correlation(), cx + dx, cy + dy, d);
                }
            }
        }
    }
    best
}

// GATEKIT_HUD_SAVE selects a copied LSV without consulting live saves.
// GATEKIT_HUD_REGIONS is a JSON array in save party order. Each entry is
// [center x, center y, diameter] in captured pixels. Use a frame whose
// portraits are visible, with distinct icons and without modal overlays.
#[test]
#[ignore = "Requires GATEKIT_TEST_PROFILE, GATEKIT_HUD_FRAME and GATEKIT_HUD_REGIONS"]
fn compare_hud_portraits() -> io::Result<()> {
    let root = profile()?;
    let (frame, regions) = capture()?;
    let portraits = if let Some(path) = std::env::var_os("GATEKIT_HUD_SAVE") {
        let path = PathBuf::from(path).canonicalize()?;
        let mut archive = Archive::open(&path)?;
        eprintln!("LSV {:?}", path.file_name().unwrap());
        let artwork = party_artwork(&root, &Container::reopen(&root)?, &mut archive, false)?;
        eprintln!("Summoner indices {:?}", artwork.summoners);
        artwork.party
    } else {
        let saves = latest_save(&root, &|_| Ok(()))?;
        let row = &saves["saves"][0];
        eprintln!("{} {}", row["slot"], row["party"]);
        save_artwork(
            &root,
            row["slot"].as_str().unwrap(),
            row["version_key"].as_str().unwrap(),
            SaveImage::Preview,
        )?
        .party
    };
    assert!(!regions.is_empty());
    assert_eq!(regions.len(), portraits.len());
    let candidates = portraits
        .into_iter()
        .enumerate()
        .map(|(i, image)| {
            let image = image.expect("missing party icon");
            eprintln!(
                "Manager {i} RGBA {:?} SHA-256 {:x}",
                image.dimensions(),
                Sha256::digest(image.as_raw())
            );
            DynamicImage::ImageRgba8(image).into_luma8()
        })
        .collect::<Vec<_>>();
    for (expected, region) in regions.into_iter().enumerate() {
        let mut scores = Vec::new();
        for (i, candidate) in candidates.iter().enumerate() {
            let (train, test, x, y, d) = fit(&frame, candidate, region);
            eprintln!(
                "HUD {expected} {region:?} Manager {i} even {train:.4} held-out {test:.4} at {x} {y} diameter {d}"
            );
            scores.push(test);
        }
        assert!(scores[expected] > 0.8, "insufficient HUD correlation");
        for (i, score) in scores.iter().enumerate() {
            assert!(
                i == expected || *score < scores[expected],
                "different character fits better"
            );
        }
    }
    Ok(())
}

fn profile() -> io::Result<PathBuf> {
    PathBuf::from(std::env::var_os("GATEKIT_TEST_PROFILE").unwrap()).canonicalize()
}

fn capture() -> io::Result<(GrayImage, Vec<[i32; 3]>)> {
    let frame = image::open(std::env::var_os("GATEKIT_HUD_FRAME").unwrap())
        .map_err(io::Error::other)?
        .to_luma8();
    let regions: Vec<[i32; 3]> =
        serde_json::from_str(&std::env::var("GATEKIT_HUD_REGIONS").unwrap())?;

    Ok((frame, regions))
}

// A matching UUID alone is insufficient. Compare a family of similarly named
// stock resources against one visible character and require a unique match.
#[test]
#[ignore = "Requires one HUD region and a GATEKIT_HUD_RESOURCE substring"]
fn compare_portrait_resources() -> io::Result<()> {
    let root = profile()?;
    let ac = Container::reopen(&root)?;
    let (frame, regions) = capture()?;
    let [region] = regions.as_slice() else {
        panic!("supply one visible character")
    };
    let query = std::env::var("GATEKIT_HUD_RESOURCE")
        .unwrap()
        .to_ascii_lowercase();
    assert!(!query.is_empty());
    let mut matches = Vec::new();
    let mut controls = 0;
    for pak in ["Shared.pak", "Gustav_Textures.pak"] {
        let mut archive = stock_pak(&root, &ac, pak)?;
        let names = archive
            .names()
            .filter(|name| {
                portrait_name(name).is_some_and(|id| id.to_ascii_lowercase().contains(&query))
            })
            .map(str::to_owned)
            .collect::<Vec<_>>();
        for name in names {
            let img = dds(&archive.read(&name)?)?;
            let (train, test, x, y, d) = fit(&frame, &img.to_luma8(), *region);
            eprintln!("{pak} {name} even {train:.4} held-out {test:.4} at {x} {y} diameter {d}");
            if test > 0.8 {
                matches.push(name)
            } else {
                controls += 1
            }
        }
    }
    assert!(controls > 0, "supply more than one possible image");
    assert_eq!(matches.len(), 1, "expected one matching icon");
    Ok(())
}
