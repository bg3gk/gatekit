//! Copy the four Story arguments while the notification is live.
use super::*;
use gatekit_sdk::inapi::StatusChange;

const TAGS: &[u8] = &[5, 4, 5, 1];
pub(super) const ROWS: &[Signature] = &[
    (1088, 3, "StatusApplied", TAGS),
    (1089, 3, "StatusRemoved", TAGS),
];

pub(in crate::player::inapi) fn relevant(id: u32) -> bool {
    id == handle(1088, 3) || id == handle(1089, 3)
}

pub(in crate::player::inapi) fn event(
    id: u32,
    args: usize,
    target: Id,
) -> Result<Option<StatusChange>> {
    if !relevant(id) {
        return Ok(None);
    }
    let values = event_values(TAGS, args).ok_or("invalid status notification")?;
    let actor = event_text(values[0]).ok_or("missing status target")?;
    if event_uuid(&actor).ok_or("invalid status target")? != target {
        return Ok(None);
    }
    let name = event_text(values[1]).ok_or("missing status name")?;
    let mut definition = [0; 128];
    definition
        .get_mut(..name.as_bytes_with_nul().len())
        .ok_or("status name too long")?
        .copy_from_slice(name.as_bytes_with_nul());
    let cause = event_text(values[2]).ok_or("missing status cause")?;
    let cause = match cause.to_bytes() {
        b"00000000-0000-0000-0000-000000000000" | b"NULL_00000000-0000-0000-0000-000000000000" => {
            [0; 16]
        }
        _ => event_uuid(&cause).ok_or("invalid status cause")?,
    };
    let change = StatusChange {
        applied: u8::from(id == handle(1088, 3)),
        definition,
        cause,
        action_id: values[3] as i32,
    };
    change.name().ok_or("invalid status name")?;
    Ok(Some(change))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TARGET: Id = 0x11223344_5566_7788_99aa_bbccddeeff00_u128.to_be_bytes();
    const CAUSE: Id = 0x01020304_0506_0708_090a_0b0c0d0e0f10_u128.to_be_bytes();

    fn args() -> Box<[Node; 4]> {
        let mut nodes = Box::new([Node::default(); 4]);
        for (i, tag) in TAGS.iter().copied().enumerate() {
            nodes[i].tag = u16::from(tag);
            nodes[i].external = u8::from(tag != 1);
            if i > 0 {
                nodes[i - 1].next = ptr::from_mut(&mut nodes[i]);
            }
        }
        nodes[0].value = c"Hero_11223344-5566-7788-99AA-BBCCDDEEFF00".as_ptr() as u64;
        nodes[1].value = c"EXAMPLE_1".as_ptr() as u64;
        nodes[2].value = c"01020304-0506-0708-090a-0b0c0d0e0f10".as_ptr() as u64;
        nodes[3].value = u64::from(u32::MAX);
        nodes
    }

    #[test]
    fn target_filter_and_expiry_keep_the_application_number() {
        let mut nodes = args();
        let at = nodes.as_ptr() as usize;
        let applied = event(handle(1088, 3), at, TARGET).unwrap().unwrap();
        assert_eq!(applied.name(), Some("EXAMPLE_1"));
        assert_eq!(
            (applied.applied, applied.cause, applied.action_id),
            (1, CAUSE, -1)
        );
        assert_eq!(event(handle(1088, 3), at, CAUSE), Ok(None));
        assert_eq!(event(handle(1086, 3), at, TARGET), Ok(None));
        assert_eq!(event(handle(1089, 1), at, TARGET), Ok(None));
        for cause in [
            c"00000000-0000-0000-0000-000000000000",
            c"NULL_00000000-0000-0000-0000-000000000000",
        ] {
            nodes[2].value = cause.as_ptr() as u64;
            let removed = event(handle(1089, 3), at, TARGET).unwrap().unwrap();
            assert_eq!(
                removed,
                StatusChange {
                    applied: 0,
                    cause: [0; 16],
                    ..applied
                }
            );
        }
        nodes[3].value = 17;
        nodes[2].value = nodes[0].value;
        let removed = event(handle(1089, 3), at, TARGET).unwrap().unwrap();
        assert_eq!((removed.cause, removed.action_id), (TARGET, 17));
    }

    #[test]
    fn a_malformed_cause_is_distinct_from_no_cause() {
        let mut nodes = args();
        let at = nodes.as_ptr() as usize;
        let decode = || event(handle(1089, 3), at, TARGET);
        nodes[2].value = c"invalid".as_ptr() as u64;
        assert!(decode().is_err());
        nodes[2].value = nodes[0].value;
        nodes[1].value = c"".as_ptr() as u64;
        assert!(decode().is_err());
        let max = CString::new([b'X'; 127].to_vec()).unwrap();
        nodes[1].value = max.as_ptr() as u64;
        assert_eq!(decode().unwrap().unwrap().name().unwrap().len(), 127);
        let long = CString::new([b'X'; 128].to_vec()).unwrap();
        nodes[1].value = long.as_ptr() as u64;
        assert!(decode().is_err());
        nodes[1].value = max.as_ptr() as u64;
        nodes[3].next = nodes.as_mut_ptr();
        assert!(decode().is_err());
    }
}
