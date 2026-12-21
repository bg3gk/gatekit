use super::*;
mod retail;

fn member<'a>(name: &'a str, data: &'a [u8], game_path: Option<&'a str>) -> Member<'a> {
    Member {
        name,
        data: Data::Bytes(data),
        game_path,
    }
}

fn build(members: &[Member<'_>]) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    write(&mut bytes, members, 2, 7)?;
    Ok(bytes)
}

fn inspect(data: &[u8], budget: u64, f: impl FnOnce(io::Result<Archive>)) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let path = std::env::temp_dir().join(format!(
        "gatekit-{}-{}.gkm",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    File::create_new(&path).unwrap().write_all(data).unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        f(Archive::open(&path, budget))
    }));
    std::fs::remove_file(path).unwrap();
    if let Err(error) = result {
        std::panic::resume_unwind(error);
    }
}

#[test]
fn bind_paths_ranges_and_roles() {
    let members = [
        member("manifest.toml", b"123", None),
        member("one", b"abc", Some("Public/a")),
        member("two", b"def", Some("Public/b")),
    ];
    let data = build(&members).unwrap();
    assert_eq!(data, build(&members).unwrap());
    assert_eq!(&data[20..22], &[2, 7]);
    inspect(&data, 1024, |a| {
        let a = a.unwrap();
        for (name, digest) in a.digests() {
            assert_eq!(
                digest.as_slice(),
                Sha256::digest(a.read(name, 1024).unwrap()).as_slice()
            );
        }
        let mut map = BTreeMap::from([
            ("one".into(), "Public/a".into()),
            ("two".into(), "Public/b".into()),
        ]);
        a.verify_projection(&map).unwrap();
        map.remove("one");
        assert!(a.verify_projection(&map).is_err());
        map.insert("manifest.toml".into(), "Public/a".into());
        assert!(a.verify_projection(&map).is_err());
        map.remove("manifest.toml");
        map.insert("one".into(), "Public/b".into());
        map.insert("two".into(), "Public/a".into());
        assert!(a.verify_projection(&map).is_err());
        let mut buf = [0; 2];
        a.read_range("one", 1, &mut buf).unwrap();
        assert_eq!(&buf, b"bc");
        assert!(a.range("one", 3, 0).is_ok());
        assert!(a.range("one", 1, u64::MAX).is_err());
        assert!(a.range("one", u64::MAX, 0).is_err());
        assert!(a.read("two", 2).is_err());
    });
    inspect(&data, 8, |a| assert!(a.is_err()));
    for offset in [8, 20, 40, 46, 48, 54, 58, 62, 70, 83, data.len() - 1] {
        let mut corrupt = data.clone();
        corrupt[offset] ^= if offset == 20 { 4 } else { 1 };
        inspect(&corrupt, 1024, |a| assert!(a.is_err(), "byte {offset}"));
    }
}

#[test]
fn guard_names_and_reserved_members() {
    for name in [
        "../test",
        "bin/NUL",
        "a\\b",
        "a:b",
        "A",
        "a/b",
        "index.lspk",
        "/absolute",
        "a/",
    ] {
        assert!(
            build(&[member("a", b"", None), member(name, b"", None)]).is_err(),
            "{name}"
        );
    }
    for name in ["manifest.toml", "index.cbor", "content.pak"] {
        assert!(build(&[member(name, b"x", Some("Public/fake"))]).is_err());
    }
}

#[test]
fn assembled_override_is_bounded_to_the_selected_member() -> io::Result<()> {
    let path = std::env::temp_dir().join(format!("gatekit-segment-{}.pak", std::process::id()));
    let source = path.with_extension("bin");
    File::create_new(&source)?.write_all(b"beforepayloadafter")?;
    let data = Data::Range(&source, 6..13);
    {
        let mut reader = data.source()?;
        assert_eq!(reader.seek(SeekFrom::End(-1))?, 6);
        assert!(reader.seek(SeekFrom::Current(2)).is_err());
        assert!(reader.seek(SeekFrom::End(-8)).is_err());
        let mut tail = Vec::new();
        reader.read_to_end(&mut tail)?;
        assert_eq!(tail, b"d");
    }
    for (start, end) in [(7, 6), (0, 19), (13, u64::MAX)] {
        assert!(Data::Range(&source, start..end).source().is_err());
    }
    let mut file = File::create_new(&path)?;
    let mut selected = member("source", b"", Some("Generated/Public/Example/Texture.dds"));
    selected.data = data;
    standalone::write_with_priority(&mut file, &[selected], 255)?;
    drop(file);
    standalone::validate(&path)?;
    let bytes = std::fs::read(&path)?;
    std::fs::remove_file(path)?;
    std::fs::remove_file(source)?;
    assert_eq!(bytes[21], 255);
    assert_eq!(&bytes[40..47], b"payload");
    assert_eq!(u64::from_le_bytes(bytes[8..16].try_into().unwrap()), 47);
    Ok(())
}

#[test]
fn direct_asset_priority_and_video_flags_are_independent() -> io::Result<()> {
    let path = std::env::temp_dir().join(format!("gatekit-direct-{}.pak", std::process::id()));
    for (name, header) in [
        ("Generated/Public/Example/Texture.DdS", [0, 100]),
        ("Generated/Public.dds", [0, 0]),
        (
            "Generated/Public/Example/Assets/Weapons/Sword.GR2",
            [0, 100],
        ),
        ("Public/Example/Assets/Characters/Body_Base.GR2", [0, 100]),
        ("Public/Example/Assets/Materials/Hair.lsf", [0, 100]),
        ("Public/Example/Assets/Sound/Camp.bnk", [0, 100]),
        ("Public/Example/Assets/Sound/123.wem", [0, 100]),
        ("Public/Example/Assets/Sound/Clip.wav", [0, 0]),
        (
            "Public/Example/ClassDescriptions/ClassDescriptions.lsx",
            [0, 100],
        ),
        ("Public/Example/Progressions/Progressions.lsx", [0, 100]),
        ("Public/Example/Lists/SpellLists.lsx", [0, 100]),
        ("Public/Example/Lists/Other.lsx", [0, 0]),
        ("Public/Example/Lists/SpellLists/Other.lsx", [0, 0]),
        ("Public/Example/Assets/Materials/Hair_Vulkan.bshd", [0, 100]),
        ("Mods/Example/Story/Dialogs/Camp/Talk.lsj", [0, 100]),
        ("Mods/Example/Story/DialogsBinary/Camp/Talk.lsf", [0, 100]),
        ("Mods/Example/Story/Dialogs/Camp/Talk.lsf", [0, 0]),
        (
            "Public/Example/Timeline/Generated/Scene_Default.lsf",
            [0, 100],
        ),
        ("Public/Example/Timeline/Generated/Scene.lsf", [0, 0]),
        ("Public/Example/RootTemplates/Scene_Default.lsf", [0, 0]),
        ("Video/Intro.bk2", [2, 0]),
        ("Public/Example/Stats/Value.txt", [0, 0]),
    ] {
        let members = [member("source", b"payload", Some(name))];
        let mut projected = Vec::new();
        write(&mut projected, &members, 0, 0)?;
        assert_eq!(projected[20..22], header);
        let mut file = File::create_new(&path)?;
        standalone::write(&mut file, &members)?;
        drop(file);
        let bytes = std::fs::read(&path)?;
        std::fs::remove_file(&path)?;
        assert_eq!(bytes[20..22], header);
        if header[0] == 2 {
            projected[20] = 0;
            inspect(&projected, 4096, |archive| assert!(archive.is_err()));
        }
    }
    Ok(())
}

#[test]
fn nested_video_inherits_priority_and_uses_the_direct_decoder_route() -> io::Result<()> {
    let mut inner = build(&[member("movie", b"frames", Some("Video/Scene.BK2"))])?;
    inner[20] = 0;
    inner[21] = 100;
    let mut outer = vec![];
    write(&mut outer, &[member(PAK, &inner, None)], 0, 0)?;
    assert_eq!(&outer[20..22], &[2, 100]);
    inspect(&outer, 4096, |a| {
        let archive = a.unwrap();
        archive.verify_projection(&BTreeMap::new()).unwrap();
        assert_eq!(archive.read(PAK, 4096).unwrap(), inner);
        let start = archive.range(PAK, 0, inner.len() as u64).unwrap().start;
        let video = u64le(&archive.rows, 256).unwrap() & ((1 << 48) - 1);
        assert!(video >= start);
        assert_eq!(&outer[video as usize..][..6], b"frames");
    });
    Ok(())
}

#[test]
fn nesting_preserves_original_bytes() {
    let inner = build(&[member("body", b"abc", Some("Public/a"))]).unwrap();
    let outer = build(&[member(PAK, &inner, None)]).unwrap();
    inspect(&outer, 4096, |a| {
        let a = a.unwrap();
        a.verify_projection(&BTreeMap::new()).unwrap();
        assert_eq!(a.read(PAK, 4096).unwrap(), inner);
    });
    for (offset, value) in [(20, 4), (38, 2), (4, 17)] {
        let mut bad = inner.clone();
        bad[offset] = value;
        assert!(build(&[member(PAK, &bad, None)]).is_err());
    }
}

#[test]
fn zip64_exact_size_and_offset_sentinels() {
    let max = u32::MAX as u64;
    for n in [max - 1, max, max + 1] {
        let e = Entry::stored("a", n, n, 42).unwrap();
        let local = e.header(false);
        let central = e.header(true);
        assert_eq!(u16le(&local, 28).unwrap(), if n >= max { 20 } else { 0 });
        assert_eq!(u16le(&central, 30).unwrap(), if n >= max { 28 } else { 0 });
        if n >= max {
            assert_eq!(u64le(&central, 67).unwrap(), n);
            assert_eq!(u64le(&local, 35).unwrap(), n);
        }
        let mut table = Table::default();
        assert_eq!(table.direct(&e, "a").is_ok(), n <= max);
    }
    for offset in [0xbeef_dead_beef, 1 << 48] {
        let mut entry = Entry::stored("a", 0, 1, 0).unwrap();
        entry.start = offset;
        assert!(Table::default().direct(&entry, "a").is_err());
    }
}

#[test]
fn zip64_count_round_trip() {
    let names: Vec<_> = (0..65536).map(|i| format!("m{i}")).collect();
    let members: Vec<_> = names.iter().map(|n| member(n, b"", None)).collect();
    for count in 65534..=65536 {
        let data = build(&members[..count]).unwrap();
        assert_eq!(
            &data[data.len() - 98..data.len() - 94] == b"PK\x06\x06",
            count >= 65535
        );
        let (_, entries) = zip::parse(&mut Cursor::new(&data), data.len() as u64, 0).unwrap();
        assert_eq!(entries.len(), count);
    }
}

#[test]
#[ignore = "Set GATEKIT_PROJECTION_PAK to a single-part v18 fixture"]
fn imported_package() {
    let pak = std::env::var_os("GATEKIT_PROJECTION_PAK").unwrap();
    let path = Path::new(&pak);
    let data = build(&[Member {
        name: PAK,
        data: Data::File(path),
        game_path: None,
    }])
    .unwrap();
    inspect(&data, 16 << 30, |a| {
        let a = a.unwrap();
        a.verify_projection(&BTreeMap::new()).unwrap();
        let range = a.range(PAK, 0, path.metadata().unwrap().len()).unwrap();
        assert_eq!(
            std::fs::read(path).unwrap(),
            data[range.start as usize..range.end as usize]
        );
        eprintln!(
            "Projected {} native rows into {} bytes",
            a.rows.len() / 272,
            data.len()
        );
    });
}

#[test]
fn deflate_requires_exact_output_and_complete_stream() {
    let raw = vec![42; 65536];
    let mut encoder = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(&raw).unwrap();
    let packed = encoder.finish().unwrap();
    let mut e = Entry::stored("independent", 0, raw.len() as u64, crc32fast::hash(&raw)).unwrap();
    e.deflate = true;
    let make = |e: &mut Entry, data: &[u8]| {
        e.packed = data.len() as u64;
        let mut bytes = e.header(false);
        bytes.extend(data);
        let start = bytes.len() as u64;
        let dir = e.header(true);
        let end = zip::end(1, dir.len() as u64, start).unwrap();
        bytes.extend(dir);
        bytes.extend(end);
        bytes
    };
    inspect(&make(&mut e, &packed), 65536, |a| {
        let a = a.unwrap();
        assert_eq!(a.read("independent", 65536).unwrap(), raw);
        assert!(a.range("independent", 0, 1).is_err());
    });
    inspect(&make(&mut e, &packed[..packed.len() - 1]), 65536, |a| {
        assert!(a.is_err())
    });
    e.size = 1;
    inspect(&make(&mut e, &packed), 1, |a| assert!(a.is_err()));
}

#[test]
fn reject_shift_alias_and_service_substitution_with_valid_zip_crc() {
    let members = [
        member("binary", b"abc", Some("Public/a")),
        member("private", b"def", None),
        member("other", b"ghi", Some("Public/b")),
    ];
    let data = build(&members).unwrap();
    let (_, entries) = zip::parse(&mut Cursor::new(&data), data.len() as u64, 1024).unwrap();
    let expected = BTreeMap::from([
        ("binary".into(), "Public/a".into()),
        ("other".into(), "Public/b".into()),
    ]);
    for start in [entries[0].start + 1, entries[1].start, entries[2].start] {
        let mut fake = entries[0].clone();
        fake.start = start;
        let mut table = Table::default();
        table.direct(&fake, "Public/a").unwrap();
        table.direct(&entries[2], "Public/b").unwrap();
        let body = table.encode().unwrap();
        let mut forged = data[..entries[3].offset as usize].to_vec();
        let e = Entry::stored(
            TABLE,
            entries[3].offset,
            body.len() as u64,
            crc32fast::hash(&body),
        )
        .unwrap();
        forged[..40].copy_from_slice(&native::header(&e, 2, 7).unwrap());
        forged.extend(e.header(false));
        forged.extend(body);
        let dir = forged.len() as u64;
        for item in entries[..3].iter().chain([&e]) {
            forged.extend(item.header(true));
        }
        forged.extend(zip::end(4, forged.len() as u64 - dir, dir).unwrap());
        inspect(&forged, 1024, |result| {
            if start == entries[2].start {
                assert!(result.is_err());
            } else {
                assert!(result.unwrap().verify_projection(&expected).is_err());
            }
        });
    }
}

#[test]
#[ignore = "Set GATEKIT_PROJECTION_LARGE to a ZIP64 fixture with a native member spanning 4 GiB"]
fn large_ranges() {
    let file = std::env::var_os("GATEKIT_PROJECTION_LARGE").unwrap();
    let a = Archive::open(Path::new(&file), 16 << 30).unwrap();
    let paths: BTreeMap<_, _> = a
        .members()
        .filter(|(name, _)| name.starts_with("Public/"))
        .map(|(n, _)| (n.to_string(), n.to_string()))
        .collect();
    a.verify_projection(&paths).unwrap();
    assert!(paths.keys().any(|name| {
        let r = a.range(name, 0, a.entry(name).unwrap().size).unwrap();
        r.start < 1 << 32 && r.end > 1 << 32
    }));
    assert!(a.members().any(|(_, size)| size > u32::MAX as u64));
}

#[test]
fn validate_inner_compression_before_rebasing() {
    let body = b"this member is stored compressed";
    let mut zlib = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    zlib.write_all(body).unwrap();
    for (method, packed) in [
        (1, zlib.finish().unwrap()),
        (2, lz4_flex::block::compress(body)),
        (3, zstd::bulk::compress(body, 1).unwrap()),
    ] {
        let mut row = [0u8; 272];
        row[0] = b'a';
        row[256] = 40;
        row[263] = method;
        row[264] = packed.len() as u8;
        row[268] = body.len() as u8;
        let table = lz4_flex::block::compress(&row);
        let mut index = 1u32.to_le_bytes().to_vec();
        index.extend((table.len() as u32).to_le_bytes());
        index.extend(table);
        let mut entry = Entry::stored(TABLE, 0, index.len() as u64, 0).unwrap();
        entry.start = 40 + packed.len() as u64;
        let mut pak = native::header(&entry, 2, 7).unwrap().to_vec();
        pak.extend(packed);
        pak.extend(index);
        let projected = build(&[member(PAK, &pak, None)]).unwrap();
        inspect(&projected, 1024, |a| {
            a.unwrap().verify_projection(&BTreeMap::new()).unwrap()
        });
        pak[40] = 0;
        assert!(build(&[member(PAK, &pak, None)]).is_err());
    }
}

#[test]
fn reject_links_and_disguised_directory_entries() {
    let data = build(&[member("member", b"x", None)]).unwrap();
    let directory = u32le(&data, data.len() - 6).unwrap() as usize;
    for attrs in [0xa000_0000u32, 0x400, 0x10, 0x08] {
        let mut bad = data.clone();
        bad[directory + 38..directory + 42].copy_from_slice(&attrs.to_le_bytes());
        inspect(&bad, 1, |a| assert!(a.is_err()));
    }
}
