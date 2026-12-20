use super::*;

#[test]
fn ambiguous_icons_do_not_mask_later_candidates_or_claim_a_winner() -> io::Result<()> {
    use crate::content::tests::{fixture, pack};
    fixture(|dir, root, _| {
        let archive = dir.join("duplicated.pak");
        let repeated = "Public/Game/GUI/Assets/A.DDS";
        let valid = "Public/Game/GUI/Assets/B.DDS";
        fs::write(
            &archive,
            pack(&[(repeated, b"a"), (repeated, b"b"), (valid, b"c")]),
        )?;
        let mut plan = Resolution::new(root);
        for member in [repeated, valid] {
            plan.loose(
                &format!("Data/{member}"),
                dir.join("custom.dds"),
                "gatekit:test/icon".into(),
                1,
            );
        }
        plan.match_icons(&archive, |_, _| Some(("import:duplicated".into(), 2)))?;
        let rows = plan.preview().collect::<Vec<_>>();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["status"], "conflict");
        assert_eq!(rows[0]["source"], "");
        assert_eq!(rows[0]["history"].as_array().unwrap().len(), 3);
        assert_eq!(rows[1]["source"], "import:duplicated");
        let mut files = crate::project::Collect::local_bundle(root, &archive, &|_| Ok(()))?;
        let error = plan.publish(&mut files, &mut BTreeSet::new()).unwrap_err();
        assert_eq!(rows[0]["reason"], error.to_string());
        Ok(())
    })
}

#[test]
fn an_incomplete_scan_never_exposes_a_partial_icon_winner() -> io::Result<()> {
    use crate::content::tests::{fixture, pack};
    fixture(|dir, root, _| {
        let archive = dir.join("first.pak");
        let member = "Public/Game/GUI/Assets/A.DDS";
        fs::write(&archive, pack(&[(member, b"first")]))?;
        let mut plan = Resolution::new(root);
        plan.loose(
            &format!("Data/{member}"),
            dir.join("custom.dds"),
            "gatekit:test/icon".into(),
            1,
        );
        plan.match_icons(&archive, |_, _| Some(("import:first".into(), 2)))?;
        let error = plan
            .match_icons(&dir.join("missing.pak"), |_, _| None)
            .unwrap_err();
        plan.incomplete_icons(&error);
        let row = plan.preview().next().unwrap();
        assert_eq!(row["status"], "conflict");
        assert_eq!(row["source"], "");
        assert!(plan.icon_collisions().next().is_none());
        Ok(())
    })
}

#[test]
fn preview_checks_individual_and_combined_icon_sizes_before_decoding() -> io::Result<()> {
    use crate::content::tests::{fixture, pack};
    fixture(|dir, root, _| {
        let archive = dir.join("sizes.pak");
        let mut plan = Resolution::new(root);
        let members = (0..6)
            .map(|n| format!("Public/Game/GUI/Assets/{n}.DDS"))
            .collect::<Vec<_>>();
        let mut bytes = pack(
            &members
                .iter()
                .map(|name| (name.as_str(), b"x".as_slice()))
                .collect::<Vec<_>>(),
        );
        // Give tiny compressed entries large declared sizes. The preview can
        // inspect the bounds without allocating or decompressing the payload.
        let list = u64::from_le_bytes(bytes[8..16].try_into().unwrap()) as usize;
        let mut index =
            lz4_flex::block::decompress(&bytes[list + 8..], 272 * members.len()).unwrap();
        for (n, row) in index.as_chunks_mut::<272>().0.iter_mut().enumerate() {
            row[263] = 2;
            let size = ICON_LIMIT + usize::from(n == 0);
            row[268..272].copy_from_slice(&(size as u32).to_le_bytes());
        }
        let index = lz4_flex::block::compress(&index);
        bytes.truncate(list + 4);
        bytes[16..20].copy_from_slice(&(index.len() as u32 + 8).to_le_bytes());
        bytes.extend_from_slice(&(index.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&index);
        fs::write(&archive, bytes)?;
        for member in &members {
            plan.loose(
                &format!("Data/{member}"),
                dir.join("custom.dds"),
                "gatekit:test/icon".into(),
                1,
            );
        }
        plan.match_icons(&archive, |_, _| Some(("import:sizes".into(), 2)))?;
        let rows = plan.preview().collect::<Vec<_>>();
        assert_eq!(rows.len(), 6);
        assert_eq!(rows[0]["status"], "conflict");
        assert!(rows[1..5].iter().all(|row| row["source"] == "import:sizes"));
        assert_eq!(rows[5]["status"], "conflict");
        let mut files = crate::project::Collect::local_bundle(root, &archive, &|_| Ok(()))?;
        let error = plan.publish(&mut files, &mut BTreeSet::new()).unwrap_err();
        assert_eq!(rows[0]["reason"], error.to_string());
        Ok(())
    })
}

#[test]
fn packed_and_loose_hud_icons_share_the_preview_winner() -> io::Result<()> {
    use crate::content::tests::{fixture, pack};
    fixture(|dir, root, _| {
        let member = "Public/Game/GUI/Assets/ClassIcons/hotbar/Bard.DDS";
        let target = format!("Data/{member}");
        let archive = dir.join("amber.pak");
        let native = dir.join("cyan.dds");
        let custom = dir.join("red.dds");
        let bytes = pack(&[(member, b"packed")]);
        fs::write(&archive, &bytes)?;
        fs::write(&native, "native")?;
        fs::write(&custom, "custom")?;
        for (order, result, provider) in [
            ("np", "native", "import:loose"),
            ("pn", "native", "import:loose"),
            ("npk", "custom", "gatekit:test/icon"),
            ("pnk", "custom", "gatekit:test/icon"),
            ("nkp", "packed", "import:amber"),
            ("knp", "packed", "import:amber"),
            ("pkn", "native", "import:loose"),
            ("kpn", "native", "import:loose"),
        ] {
            let mut plan = Resolution::new(root);
            let rank = |c| order.find(c).unwrap() + 1;
            plan.loose(&target, native.clone(), "import:loose".into(), rank('n'));
            if order.contains('k') {
                plan.loose(
                    &target,
                    custom.clone(),
                    "gatekit:test/icon".into(),
                    rank('k'),
                );
            }
            plan.match_icons(&archive, |_, _| Some(("import:amber".into(), rank('p'))))?;
            let row = plan.preview().next().unwrap();
            assert_eq!(row["source"], provider);
            assert_eq!(row["history"].as_array().unwrap().len(), order.len());
            assert_eq!(
                row["reason_code"],
                if order.contains('k') {
                    "last_replacement"
                } else {
                    "native_loose"
                }
            );
            let mut files = crate::project::Collect::local_bundle(root, &archive, &|_| Ok(()))?;
            let mut imported = BTreeSet::new();
            plan.publish(&mut files, &mut imported)?;
            assert_eq!(fs::read_to_string(&files.items[&target].0)?, result);
            assert_eq!(imported.contains(&target), result != "custom");
        }
        assert_eq!(fs::read(archive)?, bytes);
        Ok(())
    })
}

#[test]
fn replacements_require_matching_types_and_unambiguous_ownership() {
    let item = "Data/Public/Test/id.dds";
    assert!(compatible(item, "badge.DDS", Kind::Icon));
    assert!(!compatible(item, "badge.png", Kind::Texture));
    assert!(!compatible(item, "badge.dds", Kind::Model));
    for file in [
        "Data/Public/Test/unknown.bin",
        "bin/library.dll",
        "Data/Mods/Test/art.png",
    ] {
        assert!(!is_asset(file));
    }
    for (position, target) in [(0, item), (1, item), (2, "Data/Public/test/id.dds")] {
        let mut plan = Assets::default();
        plan.insert(item, "a.dds".into(), "import:a".into(), 1, None);
        plan.insert(
            target,
            "b.dds".into(),
            "gatekit:test/b".into(),
            position,
            Some(Kind::Texture),
        );
        assert_eq!(plan.preview().next().unwrap()["status"], "conflict");
    }
}

// Uncompressed, single-mip BGRA. No texture data is copied from the game.
fn swatch(bgra: [u8; 4]) -> Vec<u8> {
    let mut image = vec![0; 128];
    image[..4].copy_from_slice(b"DDS ");
    for (at, value) in [
        (4, 124u32),
        (8, 0x100f),
        (12, 64),
        (16, 64),
        (20, 256),
        (76, 32),
        (80, 0x41),
        (88, 32),
        (92, 0xff0000),
        (96, 0xff00),
        (100, 0xff),
        (104, 0xff000000),
        (108, 0x1000),
    ] {
        image[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    image.extend_from_slice(&bgra.repeat(64 * 64));
    image
}

// Centers of the bard icon, the two minimap buttons and the two hotbar
// buttons. Raw channel values differ between SDR and converted HDR captures.
const HUD: [(u32, u32); 5] = [(269, 833), (1543, 29), (1557, 40), (1171, 826), (1171, 848)];
type Samples = [[u8; 3]; HUD.len()];

fn hud_color([r, g, b]: [u8; 3]) -> Option<&'static str> {
    match (r, g, b) {
        (192.., 192.., ..=63) => Some("yellow"),
        (..=63, 192.., 192..) => Some("cyan"),
        (192.., ..=63, 192..) => Some("magenta"),
        _ => None,
    }
}

fn hud_samples(dir: &Path, stem: &str, renderer: &str) -> io::Result<(Samples, String)> {
    use image::{ImageFormat, ImageReader};
    use sha2::{Digest, Sha256};
    let name = format!("{stem}.png");
    let bytes = fs::read(dir.join(&name))?;
    assert!(
        bytes.ends_with(b"\0\0\0\0IEND\xae\x42\x60\x82"),
        "{name}: missing IEND"
    );
    let reader = ImageReader::with_format(io::Cursor::new(&bytes), ImageFormat::Png);
    assert_eq!(
        reader.into_dimensions().map_err(io::Error::other)?,
        (1600, 900),
        "{name}"
    );
    let shot = dir.join(format!("{stem}-shot.json"));
    if shot.try_exists()? {
        let sidecar: Value = serde_json::from_slice(&fs::read(shot)?)?;
        assert_eq!(sidecar["renderer"], renderer, "{name}");
        assert_eq!(sidecar["bytes"], bytes.len(), "{name}");
        assert_eq!(sidecar["width"], 1600, "{name}");
        assert_eq!(sidecar["height"], 900, "{name}");
    }
    let frame = image::load_from_memory_with_format(&bytes, ImageFormat::Png)
        .map_err(io::Error::other)?
        .into_rgb8();
    Ok((
        HUD.map(|(x, y)| frame.get_pixel(x, y).0),
        format!("{:x}", Sha256::digest(&bytes)),
    ))
}

fn hud_preview(path: &Path, observed: &str) -> io::Result<Value> {
    let preview: Value = serde_json::from_slice(&fs::read(path)?)?;
    let conflicts = preview["conflicts"]
        .as_array()
        .ok_or_else(|| fail("Expected content preview"))?;
    let mut predictions = BTreeSet::new();
    let mut reasons = BTreeSet::new();
    let mut matched = 0;
    for row in conflicts {
        let key = row["key"].as_str().unwrap_or_default().to_ascii_lowercase();
        if !key.ends_with("/classicons/hotbar/bard.dds")
            && !key.contains("/minimap/ico_plus")
            && !key.contains("/minimap/ico_minus")
        {
            continue;
        }
        matched += 1;
        reasons.insert(row["reason_code"].as_str().unwrap_or_default());
        let source = row["source"].as_str().unwrap_or_default();
        if !source.is_empty() {
            predictions.insert(source);
        }
    }
    let expected = |source: &str| match source {
        "import:Cyan" => Some("cyan"),
        "import:Yellow.pak" => Some("yellow"),
        "gatekit:gatekit/swatch" => Some("magenta"),
        _ => None,
    };
    let order = preview["priorities"]
        .as_array()
        .ok_or_else(|| fail("Expected priorities"))?
        .iter()
        .filter_map(Value::as_str)
        .filter(|id| expected(id).is_some())
        .collect::<Vec<_>>();
    let prediction = predictions.first().and_then(|source| expected(source));
    let agrees = prediction
        .filter(|_| predictions.len() == 1)
        .map(|c| c == observed);
    Ok(json!({
        "file":path.file_name().and_then(|n| n.to_str()), "order":order, "resources":matched,
        "sources":predictions, "reasons":reasons, "agrees":agrees
    }))
}

#[test]
#[ignore = "Read 1600×900 Control HUD captures under GATEKIT_HUD_CAPTURE_DIR"]
fn retail_hud_colors() -> io::Result<()> {
    let dir = std::env::var_os("GATEKIT_HUD_CAPTURE_DIR")
        .map(PathBuf::from)
        .ok_or_else(|| fail("Missing GATEKIT_HUD_CAPTURE_DIR"))?;
    let mut captures = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let path = entry?.path();
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
        {
            captures.push(path);
        }
    }
    captures.sort();
    let mut results = BTreeMap::new();
    for renderer in ["dx11", "vulkan"] {
        let control = format!("{renderer}-control-hud");
        let (baseline, digest) = hud_samples(&dir, &control, renderer)?;
        assert!(
            baseline.iter().all(|&p| hud_color(p).is_none()),
            "{control}: {baseline:?}"
        );
        assert!(
            baseline.windows(2).any(|p| p[0] != p[1]),
            "{control}: flat frame"
        );
        results.insert(
            control,
            json!({"renderer":renderer,"rgb":baseline,"sha256":digest}),
        );
        for path in &captures {
            let stem = path
                .file_stem()
                .and_then(|v| v.to_str())
                .unwrap_or_default();
            let Some(case) = stem.strip_suffix(&format!("-{renderer}")) else {
                continue;
            };
            let (samples, digest) = hud_samples(&dir, stem, renderer)?;
            let colors = samples.map(hud_color);
            let observed = colors[0].unwrap_or("stock");
            assert!(
                colors.iter().all(|&v| v == colors[0]),
                "{stem}: {samples:?}"
            );
            let delta = std::array::from_fn::<_, 5, _>(|i| {
                (0..3)
                    .map(|c| samples[i][c].abs_diff(baseline[i][c]))
                    .max()
                    .unwrap()
            });
            assert!(
                delta.iter().all(|&d| (d > 64) == (observed != "stock")),
                "{stem}: {delta:?}"
            );
            let mut preview = Value::Null;
            for key in [stem, case] {
                let file = dir.join(format!("{key}-preview.json"));
                if file.try_exists()? {
                    preview = hud_preview(&file, observed)?;
                    break;
                }
            }
            results.insert(stem.to_owned(), json!({
                "renderer":renderer, "observed":observed, "rgb":samples, "max_channel_delta":delta,
                "sha256":digest, "preview":preview
            }));
        }
    }
    println!("{}", json!({"coordinates":HUD, "captures":results}));
    assert_eq!(results["yellow-dx11"]["observed"], "yellow");
    assert_eq!(results["swatch-vulkan"]["observed"], "magenta");
    for (name, data) in results {
        assert_ne!(
            data["preview"]["agrees"], false,
            "{name}: preview disagrees with capture"
        );
    }
    Ok(())
}

#[test]
#[ignore = "Generate isolated DDS fixtures for the bard HUD on both renderers"]
fn retail_icon_fixtures() -> io::Result<()> {
    use crate::content::tests::pack;
    use std::io::Write;
    let install = std::env::var_os("BG3_INSTALL").ok_or_else(|| fail("Missing BG3_INSTALL"))?;
    let archive = Archive::open(&profile::resolve(
        &PathBuf::from(install).join("Data/Game.pak"),
    )?)?;
    let names = archive
        .names()
        .filter(|name| {
            let lower = name.to_ascii_lowercase();
            lower.starts_with("public/game/gui/assets")
                && (lower.ends_with("/classicons/hotbar/bard.dds")
                    || lower.contains("/minimap/ico_plus")
                    || lower.contains("/minimap/ico_minus"))
        })
        .collect::<Vec<_>>();
    assert!(
        names
            .iter()
            .any(|n| n.to_ascii_lowercase().ends_with("/hotbar/bard.dds"))
    );
    assert!(names.len() < 40);
    let base = profile::resolve(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"))?;
    let dir = base.join(format!("asset-probe-{}", profile::unique()?));
    fs::create_dir(&dir)?;
    let package = dir.join("Magenta");
    fs::create_dir(&package)?;
    fs::File::create_new(package.join("manifest.toml"))?.write_all(format!(
        "manifest_version=1\nid='gatekit/swatch'\ntitle='Magenta'\nauthor='GateKit'\ndescription='HUD icon test'\nversion='1.0.0'\napi=2\nbuilds=[{}]\nside='client'\nschema=1\n[resources]\nchanges='Changes.toml'\n",crate::player::BUILD).as_bytes())?;
    fs::File::create_new(package.join("icon.dds"))?.write_all(&swatch([255, 0, 255, 255]))?;
    let mut changes = fs::File::create_new(package.join("Changes.toml"))?;
    let yellow = swatch([0, 255, 255, 255]);
    let cyan = swatch([255, 255, 0, 255]);
    let mut members = vec![];
    for name in names {
        let target = format!("Data/{name}");
        crate::project::package_target(&target)?;
        writeln!(
            changes,
            "[[change]]\ntarget='{target}'\nkind='icon'\noperation='Replace'\nvalue='icon.dds'"
        )?;
        let path = dir.join("Cyan").join(&target);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::File::create_new(path)?.write_all(&cyan)?;
        members.push((name, yellow.as_slice()));
    }
    fs::File::create_new(dir.join("Yellow.pak"))?.write_all(&pack(&members))?;
    eprintln!("Asset fixtures {}", dir.display());
    Ok(())
}
