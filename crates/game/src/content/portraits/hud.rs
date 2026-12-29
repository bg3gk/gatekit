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
        let artwork = party_artwork(
            &root,
            &Container::reopen(&root)?,
            &mut archive,
            SaveImage::Preview,
            None,
        )?;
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

// An archive path cannot be inferred from pixels. The LSV supplies the key.
// Compare different images on both the fitting and the held-out pixels.
fn unique_match(expected: (f64, f64), others: &[(f64, f64)]) -> bool {
    expected.0 > 0.8
        && expected.1 > 0.8
        && others.iter().any(|&(_, test)| test <= 0.8)
        && others
            .iter()
            .all(|&(train, test)| train < expected.0 && test < expected.1)
}

#[test]
fn similar_artwork_needs_an_independent_winner() {
    let expected = (0.95, 0.94);
    let control = (0.5, 0.55);
    assert!(unique_match(expected, &[control, (0.85, 0.83)]));
    assert!(!unique_match(expected, &[control, expected]));
    assert!(!unique_match(expected, &[control, (0.96, 0.83)]));
    assert!(!unique_match(expected, &[control, (0.85, 0.97)]));
    assert!(!unique_match((0.92, 0.79), &[control]));
    assert!(!unique_match(expected, &[]));
}

#[test]
#[ignore = "Requires GATEKIT_HUD_SAVE, one HUD region and a GATEKIT_HUD_RESOURCE substring"]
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
    let save = PathBuf::from(std::env::var_os("GATEKIT_HUD_SAVE").unwrap()).canonicalize()?;
    let mut lsv = Archive::open(&save)?;
    let info = serde_json::from_slice(&lsv.read("SaveInfo.json")?)?;
    let tree = lsf::decode(&lsv.read("meta.lsf")?)?;
    let leader = saves::metadata(&tree)?
        .get("LeaderName")
        .map_or("", String::as_str);
    let party = saves::party(&tree, &info, leader);
    let keys: Vec<_> = party
        .iter()
        .enumerate()
        .filter_map(|(i, member)| Some((i, member["icon"].as_str()?)))
        .filter(|(_, key)| key.to_ascii_lowercase().contains(&query))
        .collect();
    let &[(member, expected)] = keys.as_slice() else {
        panic!("select a single saved portrait")
    };
    let output = std::env::var_os("GATEKIT_HUD_EXPORT").map(PathBuf::from);
    if let Some(dir) = &output {
        std::fs::create_dir(dir)?;
    }
    // A named resource can override an existing generated portrait. Keep
    // that comparison separate from the search among stock textures.
    let blob = custom(&mut lsv)?;
    let components = Components::parse(&blob)?;
    let owners = components.owners(&party, leader)?;
    let icons = components.rows("game.icon.v0.CharacterCreationCustomIconComponent", 16)?;
    if let Some(icon) = icons.get(&owners[member])
        && let Some(image) = components.embedded(icon)?
    {
        let img = artwork::decode(image)?;
        let (train, test, ..) = fit(&frame, &img.to_luma8(), *region);
        eprintln!("Embedded WebP even {train:.4} held-out {test:.4}");
        if let Some(dir) = &output {
            let mut file = std::fs::File::create_new(dir.join("embedded.png"))?;
            img.write_to(&mut file, image::ImageFormat::Png)
                .map_err(io::Error::other)?;
        }
    }
    let mut winner = None;
    let mut others = Vec::new();
    let mut index = 0;
    for pak in SaveArtwork::RESOURCE_PACKS {
        let mut archive = stock_pak(&root, &ac, pak)?;
        let names = archive
            .names()
            .filter(|name| {
                portrait_name(name).is_some_and(|id| id.to_ascii_lowercase().contains(&query))
            })
            .map(str::to_owned)
            .collect::<Vec<_>>();
        for name in names {
            let bytes = archive.read(&name)?;
            let img = dds(&bytes)?;
            index += 1;
            if let Some(dir) = &output {
                let mut file = std::fs::File::create_new(dir.join(format!("{index}.png")))?;
                img.write_to(&mut file, image::ImageFormat::Png)
                    .map_err(io::Error::other)?;
            }
            let (train, test, x, y, d) = fit(&frame, &img.to_luma8(), *region);
            eprintln!(
                "{index} {pak} {name} even {train:.4} held-out {test:.4} at {x} {y} diameter {d}"
            );
            if portrait_name(&name) == Some(expected) {
                if let Some((original, _)) = &winner {
                    assert!(&bytes == original, "different DDS files for the saved key");
                } else {
                    winner = Some((bytes, (train, test)));
                }
            } else {
                others.push((train, test));
            }
        }
    }
    let (_, score) = winner.expect("missing saved icon");
    assert!(
        unique_match(score, &others),
        "saved icon is not a unique visual match"
    );
    Ok(())
}
