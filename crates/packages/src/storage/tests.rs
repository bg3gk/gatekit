use super::*;

fn record() -> Record {
    Record {
        owner: "vendor/example".into(),
        key: "state".into(),
        visibility: Visibility::Internal,
        schema_id: "gear".into(),
        schema_digest: "a".repeat(64),
        encoding: "custom".into(),
    }
}

fn example() -> Envelope {
    Envelope {
        snapshot: Snapshot {
            build: "27290467".into(),
            image_sha256: "b".repeat(64),
            renderer: "dx11".into(),
            modules: None,
            packages: Some(vec![]),
            decisions: vec![],
            outcomes: vec![],
            physical: None,
            reloads: Default::default(),
        },
        frames: vec![Frame::new(record(), &[255, 1, 0]).unwrap()],
    }
}

fn seal(bytes: &mut [u8]) {
    let (body, trailer) = bytes.split_at_mut(bytes.len() - 32);
    trailer.copy_from_slice(&Sha256::digest(body));
}

#[test]
fn physical_queue_is_ordered_and_validated() {
    let mut e = example();
    let ordinary = Physical::Module {
        uuid: "49f3fa90-6f58-4091-9a1b-80df6ecbad01".into(),
        sha256: "1".repeat(64),
    };
    e.snapshot.physical = Some(vec![
        Physical::Import {
            sha256: "2".repeat(64),
        },
        ordinary.clone(),
        Physical::External {
            sha256: "3".repeat(64),
        },
    ]);
    assert_eq!(Envelope::decode(&e.encode().unwrap()).unwrap(), e);
    e.snapshot.physical.as_mut().unwrap().push(ordinary);
    assert!(e.encode().is_err());
    e.snapshot.physical = Some(vec![Physical::Import {
        sha256: "wrong".into(),
    }]);
    assert!(e.encode().is_err());
}

#[test]
fn retained_unknown_frame_survives_activation_change() {
    let mut envelope = example();
    let frame = &envelope.frames[0];
    let mut metadata: ciborium::Value = cbor::decode(&frame.raw[FRAME_HEADER..frame.body]).unwrap();
    metadata
        .as_map_mut()
        .unwrap()
        .push(("extra".into(), ciborium::Value::Bytes(vec![0xff, 0])));
    let encoded = cbor::encode(&metadata).unwrap();
    let mut raw = ((FRAME_HEADER + encoded.len() + frame.bytes().len()) as u64)
        .to_le_bytes()
        .to_vec();
    raw.extend((encoded.len() as u32).to_le_bytes());
    raw.extend(encoded);
    raw.extend(frame.bytes());
    envelope.frames[0] = Frame::decode(&raw).unwrap();
    let mut loaded = Envelope::decode(&envelope.encode().unwrap()).unwrap();
    assert_eq!(loaded, envelope);
    loaded.snapshot.packages = None;
    let loaded = Envelope::decode(&loaded.encode().unwrap()).unwrap();
    assert_eq!(loaded.frames[0].encoded(), raw);
    assert_eq!(loaded.frames[0].metadata(), &record());
}

#[test]
fn integrity_covers_every_byte() {
    let mut raw = example().encode().unwrap();
    assert_eq!(&raw[..8], b"GKSV\0\0\0\0");
    for i in 0..raw.len() {
        raw[i] ^= 1;
        assert!(Envelope::decode(&raw).is_err());
        raw[i] ^= 1;
    }
}

#[test]
fn structural_checks_are_independent_of_outer_digest() {
    let src = example().encode().unwrap();
    let frame = HEADER + u64::from_le_bytes(src[16..24].try_into().unwrap()) as usize;
    for (i, len) in [
        (4, 4),
        (8, 8),
        (16, 8),
        (24, 4),
        (frame, 8),
        (frame + 8, 4),
        (src.len() - 33, 1),
    ] {
        let mut raw = src.clone();
        raw[i..i + len].fill(0xfe);
        seal(&mut raw);
        assert!(Envelope::decode(&raw).is_err());
    }
    let mut raw = src;
    raw[24..28].fill(0);
    seal(&mut raw);
    assert!(Envelope::decode(&raw).is_err());
}

#[test]
fn snapshot_tracks_observation_independently_of_records() {
    let mut envelope = example();
    envelope.snapshot.packages = Some(
        [
            Activation::Failed,
            Activation::Active,
            Activation::Unconfirmed,
        ]
        .into_iter()
        .zip(["vendor/example", "vendor/other", "vendor/patch"])
        .map(|(activation, id)| Package {
            id: id.into(),
            activation,
            version: "1.0.0".into(),
            variant: "default".into(),
            sha256: "0".repeat(64),
            options: BTreeMap::from([("enabled".into(), "false".into())]),
            schemas: BTreeMap::from([("gear".into(), "a".repeat(64))]),
        })
        .collect(),
    );
    envelope.snapshot.decisions.push(Decision {
        choice: crate::resources::Decision {
            record: crate::resources::Key {
                schema: "rule".into(),
                id: "example".into(),
            },
            path: vec!["name".into()],
            participants: "a".repeat(64),
            selected: "b".repeat(64),
        },
        result: String::new(),
    });
    let bytes = envelope.encode().unwrap();
    assert_eq!(Envelope::decode(&bytes).unwrap(), envelope);
    envelope.snapshot.modules = Some(vec![]);
    assert_ne!(envelope.encode().unwrap(), bytes);
}

#[test]
fn edits_require_owner_and_exact_schema() {
    let mut envelope = example();
    let owner = "vendor/example";
    let mut other_schema = record();
    other_schema.schema_digest = "d".repeat(64);
    for change in [None, Some(&[0][..])] {
        assert_eq!(
            envelope
                .edit("other/package", record(), change)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            envelope
                .edit(owner, other_schema.clone(), change)
                .unwrap_err()
                .kind(),
            io::ErrorKind::Unsupported
        );
    }
    assert_eq!(envelope, example());
    envelope.edit(owner, record(), Some(&[])).unwrap();
    assert!(envelope.frames[0].bytes().is_empty());
    envelope.edit(owner, record(), None).unwrap();
    assert!(envelope.frames.is_empty());
    envelope.edit(owner, record(), Some(&[1])).unwrap();
    assert_eq!(envelope.frames[0].bytes(), &[1]);
}

#[test]
fn record_limits_and_identity() {
    let mut envelope = example();
    envelope.frames.clear();
    assert_eq!(
        Envelope::decode(&envelope.encode().unwrap()).unwrap(),
        envelope
    );
    assert!(Frame::new(record(), &vec![1; SECTION_LIMIT + 1]).is_err());
    let frame = Frame::new(record(), &vec![0; SECTION_LIMIT]).unwrap();
    envelope.frames.push(frame.clone());
    assert_eq!(
        Envelope::decode(&envelope.encode().unwrap()).unwrap(),
        envelope
    );
    envelope.frames.push(frame);
    assert!(envelope.encode().is_err());
}

fn table() -> Vec<Module> {
    (1..=15)
        .map(|i| Module {
            uuid: format!("10000000-0000-0000-0000-{i:012x}"),
            version: "36028797018963976".into(),
            sha256: Some("b".repeat(64)),
        })
        .collect()
}

#[test]
fn staged_and_direct_envelopes_are_identical() {
    let mut envelope = example();
    envelope.snapshot.build = "gmodules".into();
    let staged = envelope.clone().stage().unwrap();
    for modules in [None, Some(vec![]), Some(table())] {
        envelope.snapshot.modules = modules.clone();
        let bytes = staged.finish(modules).unwrap();
        assert_eq!(bytes, envelope.encode().unwrap());
        assert_eq!(Envelope::decode(&bytes).unwrap(), envelope);
    }
    let mut duplicate = table();
    duplicate.push(duplicate[0].clone());
    assert!(staged.finish(Some(duplicate)).is_err());
    let mut invalid = table();
    invalid[0].version = "18446744073709551616".into();
    assert!(staged.finish(Some(invalid)).is_err());
    let mut invalid = table();
    invalid[0].uuid = "00000000-0000-0000-0000-000000000000".into();
    assert!(staged.finish(Some(invalid)).is_err());
    assert!(envelope.stage().is_err());
}

#[test]
#[ignore = "measure in release mode with --nocapture"]
fn staged_envelope_cost() -> io::Result<()> {
    use std::{hint::black_box, time::Instant};
    let modules = table();
    for bytes in [0, 65536, 1 << 20, RECORDS_LIMIT] {
        let mut data = example();
        data.frames.clear();
        for i in 0..bytes.div_ceil(SECTION_LIMIT) {
            let mut meta = record();
            meta.key = format!("data-{i}");
            data.frames
                .push(Frame::new(meta, &vec![42; bytes.min(SECTION_LIMIT)])?);
        }
        let mut prepare = vec![];
        let mut finish = vec![];
        for _ in 0..21 {
            let input = data.clone();
            let modules = modules.clone();
            let start = Instant::now();
            let staged = input.stage()?;
            prepare.push(start.elapsed().as_nanos());
            let start = Instant::now();
            let raw = staged.finish(Some(modules))?;
            finish.push(start.elapsed().as_nanos());
            black_box(raw);
        }
        prepare.sort();
        finish.sort();
        let stats = |v: &[u128]| [v[0], v[10], v[20]];
        println!(
            "{bytes} owner bytes, 15 modules, 21 samples min/median/max ns, prepare {:?}, finish {:?}",
            stats(&prepare),
            stats(&finish)
        );
    }
    Ok(())
}
