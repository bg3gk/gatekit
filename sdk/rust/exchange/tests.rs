use super::*;

crate::service! {
    pub mod adjust {
        operation: "sample/torch/adjust", generation: 1,
        side: "client", phase: "fit", description: "Adjust each torch mount.",
        request Mount { owner: u64 },
        response Offset { owner: u64, distance: f32 },
    }
}

#[test]
fn a_bad_fit_record_discards_only_the_batch_from_that_contributor() {
    use adjust::{Offset, SERVICE};
    let row = |owner| Offset {
        owner,
        distance: 0.005,
    };
    let replies = [row(u64::MAX), row(2), row(3), row(4), row(5), row(6)];
    let mut records = replies.map(|reply| {
        let mut bytes = [0; Offset::SIZE];
        reply.encode(&mut bytes).unwrap();
        bytes
    });
    let output = records.as_flattened_mut();
    assert_eq!(
        decode_transform::<Offset>(SERVICE, output, 2).unwrap(),
        replies
    );
    let at = 4 * Offset::SIZE - size_of::<f32>();
    output[at..at + 4].copy_from_slice(&f32::NAN.to_le_bytes());
    assert_eq!(
        Offset::decode(&output[3 * Offset::SIZE..4 * Offset::SIZE]),
        None
    );
    for (count, expected) in [(1, vec![0, 1, 2, 4, 5]), (2, vec![0, 1, 4, 5])] {
        let valid = expected.into_iter().map(|i| replies[i]).collect::<Vec<_>>();
        assert_eq!(decode_transform(SERVICE, output, count), Some(valid));
    }
    assert_eq!(decode_transform::<Offset>(SERVICE, output, 6), None);
    let other = Service {
        phase: "visibility",
        ..SERVICE
    };
    assert_eq!(decode_transform::<Offset>(other, output, 2), None);
}

#[test]
fn fit_requires_unambiguous_contributor_boundaries() {
    use adjust::{Mount, Offset, SERVICE};
    let request = Mount { owner: u64::MAX };
    assert!(encode::<Mount>(crate::export_service!(adjust).0, &[]).is_none());
    let mut input = [0; Mount::SIZE];
    request.encode(&mut input).unwrap();
    assert_eq!(Mount::decode(&input), Some(request));
    let decode = |bytes: &[u8], count| decode_transform::<Offset>(SERVICE, bytes, count);
    assert_eq!(decode(&[], 1), Some(Vec::new()));
    assert_eq!(decode(&[], 0), None);
    assert_eq!(decode(&[], usize::MAX), None);
    let output = [0; Offset::SIZE * 4];
    assert_eq!(decode(&output[..output.len() - 1], 2), None);
    assert_eq!(decode(&output[..Offset::SIZE * 3], 2), None);
    assert_eq!(decode(&output, 0), None);
    assert_eq!(decode_transform::<Mount>(SERVICE, &output, 2), None);
}

crate::service! {
    pub mod shade {
        operation: "sample/torch/shade", generation: 7,
        side: "client", phase: "catalog_changed", description: "Choose the lamp tint.",
        request Lamp { owner: u64, tint: [u32; 1] },
        response Tint { owner: u64, tint: u32 },
    }
}

const SIZE: usize = descriptor_size(shade::SERVICE);
const SHAPE: [u8; SIZE] = descriptor(shade::SERVICE);

fn original(input: shade::Lamp) -> shade::Tint {
    shade::Tint {
        owner: input.owner,
        tint: input.tint[0],
    }
}

fn dim(input: shade::Lamp) -> shade::Tint {
    shade::Tint {
        owner: input.owner,
        tint: input.tint[0] / 2,
    }
}

crate::native_responder!(shade, dim);

#[test]
fn both_entries_preserve_record_order_and_exact_identifiers() {
    unsafe extern "C" {
        fn GateKitResponderV1(src: *const u8, n: usize, dst: *mut u8, m: usize) -> i32;
    }
    let fallback: Handler = crate::replaceable_handler!(shade, original);
    let replacement: Handler = GateKitResponderV1;
    let ids = [(1 << 53) + 1, (1 << 53) + 2, u64::MAX];
    let mut requests = [0; shade::Lamp::SIZE * 3];
    let mut responses = [0; shade::Tint::SIZE * 3];
    for (record, owner) in requests
        .as_chunks_mut::<{ shade::Lamp::SIZE }>()
        .0
        .iter_mut()
        .zip(ids)
    {
        let input = shade::Lamp { owner, tint: [42] };
        input.encode(record).unwrap();
        assert_eq!(shade::Lamp::decode(record), Some(input));
    }
    for (entry, tint) in [(fallback, 42), (replacement, 21)] {
        let size = responses.len();
        let mut call = |n, m| unsafe { entry(requests.as_ptr(), n, responses.as_mut_ptr(), m) };
        assert_ne!(call(requests.len() - 1, size), 0);
        assert_ne!(call(requests.len(), size - 1), 0);
        assert_eq!(call(requests.len(), size), 0);
        for (record, owner) in responses
            .as_chunks::<{ shade::Tint::SIZE }>()
            .0
            .iter()
            .zip(ids)
        {
            let expected = shade::Tint { owner, tint };
            let mut encoded = [0; shade::Tint::SIZE];
            expected.encode(&mut encoded).unwrap();
            assert_eq!(record, &encoded);
            assert_eq!(shade::Tint::decode(record), Some(expected));
        }
    }
}

#[test]
fn resident_sections_allow_padding_and_distinct_generations() {
    let next = descriptor::<SIZE>(Service {
        generation: 8,
        ..shade::SERVICE
    });
    let data = [&[0; 4][..], &SHAPE, &[0; 12], &next, &[0; 8]].concat();
    let loaded = units(&data).unwrap();
    assert_eq!(loaded.len(), 2);
    assert_eq!(loaded[0].bytes(), SHAPE);
    let imported = crate::import_service!(shade, "Shade").0;
    assert_eq!(loaded[0].operation, imported.operation);
    assert_eq!(loaded[0].phase, shade::PHASE);
    assert_eq!(loaded[0].generation, shade::GENERATION);
    assert_eq!(loaded[0].abi, crate::ABI);
    assert_eq!(loaded[0].request, shade::Lamp::SIZE);
    assert_eq!(loaded[0].response, shade::Tint::SIZE);
    assert_ne!(loaded[0], loaded[1]);
    assert!(units(&[SHAPE, SHAPE].concat()).is_err());
}

fn offset(needle: &[u8]) -> usize {
    SHAPE
        .windows(needle.len())
        .position(|w| w == needle)
        .unwrap()
}

#[test]
fn matching_strides_do_not_identify_a_compatible_responder() {
    let current = units(&SHAPE).unwrap()[0];
    for (from, to) in [
        ("shade", "other"),
        ("catalog_changed", "another_trigger"),
        ("Lamp", "Item"),
        ("Tint", "Glow"),
        ("owner", "actor"),
        ("u64", "i64"),
        ("u32", "f32"),
    ] {
        let mut changed = SHAPE;
        let start = offset(from.as_bytes());
        changed[start..start + from.len()].copy_from_slice(to.as_bytes());
        let replacement = units(&changed).unwrap()[0];
        assert_eq!(replacement.request, current.request);
        assert_eq!(replacement.response, current.response);
        assert_ne!(replacement, current);
    }
    let mut scalar = SHAPE;
    scalar[offset(b"u32") + 3] = 0;
    assert_ne!(units(&scalar).unwrap()[0], current);
}

#[test]
fn descriptors_are_bounded_and_consume_exactly_one_complete_layout() {
    for limit in 0..SHAPE.len() {
        assert!(units(&SHAPE[..limit]).is_err());
    }
    assert!(units(&vec![0; LIMIT + 1]).is_err());
    let mut trailing = SHAPE.to_vec();
    trailing.push(0);
    trailing[4..8].copy_from_slice(&((SIZE + 1) as u32).to_le_bytes());
    assert!(units(&trailing).is_err());
    for (start, value) in [
        (0, 1),
        (4, 0),
        (4, u32::MAX),
        (8, crate::ABI + 1),
        (12, 0),
        (16, 0),
        (20, 13),
        (24, u32::MAX),
        (offset(b"Lamp") + 4, u32::MAX),
        (offset(b"u32") + 3, 2),
        (offset(b"u32") + 7, u32::MAX),
        (offset(b"u32") + 11, 3),
    ] {
        let mut invalid = SHAPE;
        invalid[start..start + 4].copy_from_slice(&value.to_le_bytes());
        assert!(units(&invalid).is_err(), "accepted {start} = {value}");
    }
    for needle in ["client", "sample", "u32", "owner"] {
        let mut invalid = SHAPE;
        invalid[offset(needle.as_bytes())] = 0xff;
        assert!(units(&invalid).is_err());
    }
    let server = descriptor::<SIZE>(Service {
        side: "server",
        ..shade::SERVICE
    });
    assert!(units(&server).is_err());
}
