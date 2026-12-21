//! Check physical delivery only. No game or decoder is involved.
use super::*;
use crate::archive::Directory;
use sha2::{Digest, Sha256};

#[test]
#[ignore = "Set GATEKIT_TEST_BG3_DATA to a complete retail Data directory"]
fn whole_resource_ranges() -> io::Result<()> {
    let data = std::path::PathBuf::from(std::env::var_os("GATEKIT_TEST_BG3_DATA").unwrap());
    let mut samples = BTreeMap::new();
    let mut missing = Vec::new();
    for (package, queries) in [
        (
            "Textures",
            &[("", "/hum_fs_nkd_body_nightsong_bma.dds")][..],
        ),
        (
            "VirtualTextures",
            &[
                ("albedo_normal_physical_8_80889", ".gtp"),
                ("albedo_normal_physical_8", ".gts"),
            ],
        ),
        (
            "Models",
            &[("", "/hum_fs_nkd_body_a.gr2"), ("", "/hum_fs_base.gr2")],
        ),
        ("Effects", &[("", ".lsfx")]),
        ("Materials", &[("/materials/", "_dx11.bshd")]),
        ("SharedSoundBanks", &[("", "/spells.bnk")]),
        ("SharedSounds", &[("", ".wem")]),
        ("Gustav_Video", &[("", ".bk2")]),
        ("Game", &[("", ".xaml")]),
        (
            "Gustav",
            &[
                (
                    "/story/dialogsbinary/",
                    "/int_emperorrevealed_ad_emperordead.lsf",
                ),
                ("/timeline/", "/int_emperorrevealed_ad_emperordead.lsf"),
                (
                    "/timeline/",
                    "/int_emperorrevealed_ad_emperordead_scene.lsf",
                ),
            ],
        ),
        (
            "Shared",
            &[
                ("public/shared/classdescriptions/", "/classdescriptions.lsx"),
                ("public/shared/progressions/", "/progressions.lsx"),
                ("/materials/", ".lsf"),
                ("public/shared/stats/generated/data/", "/object.txt"),
                ("public/shared/stats/generated/data/", "/spell_target.txt"),
                ("public/shared/stats/generated/", "/treasuretable.txt"),
            ],
        ),
        (
            "Localization/English",
            &[("", "localization/english/english.loca")],
        ),
    ] {
        let archive = Directory::open(&data.join(format!("{package}.pak")))
            .map_err(|e| io::Error::other(format!("{package}: {e}")))?;
        for &(fragment, extension) in queries {
            let candidates = (0..archive.len()).filter_map(|i| {
                let (name, Some(size)) = archive.member(i)? else {
                    return None;
                };
                let lower = name.to_ascii_lowercase();
                (lower.contains(fragment) && lower.ends_with(extension) && size > 0)
                    .then_some((size, name, i))
            });
            let Some((len, name, index)) = candidates.min() else {
                let names = (0..archive.len())
                    .filter_map(|i| archive.member(i).map(|m| m.0))
                    .take(2)
                    .collect::<Vec<_>>();
                missing.push(format!(
                    "{package} {fragment} {extension}, first entries {names:?}"
                ));
                continue;
            };
            assert!(len <= 128 << 20);
            let mut bytes = vec![];
            while bytes.len() < len as usize {
                let size = (len as usize - bytes.len()).min(crate::archive::MAX);
                bytes.extend(archive.range(index, bytes.len() as u64, size)?);
            }
            eprintln!("{package} {name} {len} {:x}", Sha256::digest(&bytes));
            samples.insert(name.to_owned(), bytes);
        }
    }
    assert!(missing.is_empty(), "{missing:?}");
    let members = samples
        .iter()
        .map(|(name, bytes)| member(name, bytes, Some(name)))
        .collect::<Vec<_>>();
    let bytes = build(&members)?;
    inspect(&bytes, MAX_OUTPUT, |archive| {
        let archive = archive.unwrap();
        let mapping = samples.keys().map(|n| (n.clone(), n.clone())).collect();
        archive.verify_projection(&mapping).unwrap();
        for (name, expected) in &samples {
            let range = archive.range(name, 0, expected.len() as u64).unwrap();
            assert!(
                &bytes[range.start as usize..range.end as usize] == expected.as_slice(),
                "{name}"
            );
        }
    });
    Ok(())
}
