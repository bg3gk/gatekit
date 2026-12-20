use super::wasm::batch;

crate::service! {
    pub mod sample {
        operation: "example/light/query", generation: 1,
        side: "client", phase: "ready", description: "Read the lamp transform.",
        request Request { id: u64 },
        response Response { position: [f32; 3], owner: u64 },
    }
}

use sample::{Request, Response};

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn references_select_the_same_record_and_generation() {
    let service = crate::export_service!(sample).0;
    let import = crate::import_service!(sample, "Query").0;
    assert_eq!(import.operation, service.operation);
    assert_eq!(service.generation, 1);
    assert_eq!(sample!(), "gatekit:example/light/query@1");
    assert_eq!(service.request.size, 8);
    assert_eq!(import.response.size, 20);
    assert_eq!(import.response.fields[0].count, 3);
}

#[test]
fn annotated_fields_have_no_native_padding_and_failures_never_write() {
    let invalid = Response {
        position: [0.0, 1.0, f32::NAN],
        owner: u64::MAX,
    };
    let mut bytes = [7; Response::SIZE];
    assert!(invalid.encode(&mut bytes).is_none());
    assert_eq!(bytes, [7; 20]);
    let valid = Response {
        position: [1.0, 0.5, 0.0],
        ..invalid
    };
    assert!(valid.encode(&mut bytes[..19]).is_none());
    assert_eq!(bytes, [7; 20]);
    valid.encode(&mut bytes).unwrap();
    assert_eq!(&bytes[..4], &1f32.to_le_bytes());
    assert_eq!(&bytes[12..], &u64::MAX.to_le_bytes());
    assert_eq!(Response::decode(&bytes), Some(valid));
    assert!(Response::decode(&bytes[..19]).is_none());
    bytes[4..8].copy_from_slice(&f32::INFINITY.to_le_bytes());
    assert!(Response::decode(&bytes).is_none());
}

#[test]
fn in_place_guest_preserves_record_order_for_both_stride_directions() {
    let mut bytes = [0u8; 60];
    let expand = |input: Request| Response {
        position: [1.0; 3],
        owner: input.id,
    };
    let shrink = |output: Response| Request { id: output.owner };
    for (part, id) in bytes
        .as_chunks_mut::<8>()
        .0
        .iter_mut()
        .zip([1, u64::MAX, 7])
    {
        Request { id }.encode(part).unwrap();
    }
    let expected = bytes;
    assert_eq!(batch(&mut bytes, -1, expand), None);
    assert_eq!(batch(&mut bytes, 23, expand), None);
    assert_eq!(batch(&mut bytes, 32, expand), None);
    assert_eq!(bytes, expected);
    assert_eq!(batch(&mut bytes, 24, expand), Some(60));
    assert_eq!(Response::decode(&bytes[20..40]).unwrap().owner, u64::MAX);
    assert_eq!(batch(&mut bytes, 60, shrink), Some(24));
    assert_eq!(&bytes[..24], &expected[..24]);
    assert_eq!(Request::decode(&bytes[16..24]).unwrap().id, 7);
}
