use super::*;

const FLAG: StoryFlag = StoryFlag {
    target: Target {
        world: (1 << 53) + 1,
        uuid: [0xa5; 16],
        instance: u64::MAX,
    },
    uuid: StoryFlag::INVESTIGATED_POOL,
};

const START: ReactionCursor = ReactionCursor {
    world: FLAG.target.world,
    session: 42,
    id: (1 << 53) + 2,
    position: 0,
};

#[test]
fn only_the_supported_flag_and_a_complete_target_can_cross_the_boundary() {
    let mut bytes = [0; 48];
    FLAG.encode(&mut bytes).unwrap();
    assert_eq!(Target::decode(&bytes[..32]), Some(FLAG.target));
    assert_eq!(
        format_uuid(bytes[32..].try_into().unwrap()),
        "62211be4-0313-4bce-b14a-3e4bfd409235"
    );
    assert_eq!(StoryFlag::decode(&bytes), Some(FLAG));
    assert_eq!(StoryFlag::decode(&bytes[..47]), None);
    assert_eq!(StoryFlag::decode(&[0; 49]), None);
    for range in [0..8, 8..24, 24..32, 32..48] {
        let mut invalid = bytes;
        invalid[range].fill(0);
        assert_eq!(StoryFlag::decode(&invalid), None);
    }
    let mut other = FLAG;
    other.uuid[15] ^= 1;
    assert!(!other.valid());
    assert!(other.encode(&mut bytes).is_none());
    bytes[47] ^= 1;
    assert_eq!(StoryFlag::decode(&bytes), None);
}

fn decode(bytes: &[u8], previous: ReactionCursor) -> Result<Option<StoryFlagUpdate>, Error> {
    server_watch::decode_update(bytes, previous)
}

#[test]
fn clear_idle_unavailable_passive_and_direct_reads_are_distinct() {
    assert_eq!(decode(&encode_story_flag_update(Ok(None)), START), Ok(None));
    assert_eq!(
        decode(&encode_story_flag_update(Err(Error::Unavailable)), START),
        Err(Error::Unavailable)
    );
    let mut previous = START;
    for (position, set, request) in [(1, 0, 0), (2, 1, 0), (3, 1, u64::MAX), (4, 0, 0)] {
        let row = StoryFlagUpdate {
            cursor: ReactionCursor { position, ..START },
            state: StoryFlagState { set, request },
        };
        let bytes = encode_story_flag_update(Ok(Some(row)));
        assert_eq!(bytes.len(), 46);
        assert_eq!(&bytes[..2], &[0, 1]);
        assert_eq!(&bytes[34..38], &set.to_le_bytes());
        assert_eq!(&bytes[38..], &request.to_le_bytes());
        assert_eq!(decode(&bytes, previous), Ok(Some(row)));
        previous = row.cursor;
    }
}

#[test]
fn wrong_reader_gap_corrupt_flag_and_requested_baseline_fail_closed() {
    let row = StoryFlagUpdate {
        cursor: ReactionCursor {
            position: 1,
            ..START
        },
        state: StoryFlagState { set: 0, request: 0 },
    };
    let bytes = encode_story_flag_update(Ok(Some(row)));
    for offset in [2, 10, 18] {
        let mut other = bytes.clone();
        other[offset] ^= 1;
        assert_eq!(decode(&other, START), Err(Error::Stale));
    }
    assert_eq!(decode(&bytes, row.cursor), Err(Error::Changed));
    for offset in [1, 34, 38] {
        let mut malformed = bytes.clone();
        malformed[offset] = 2;
        assert_eq!(decode(&malformed, START), Err(Error::Unavailable));
    }
    for n in 0..bytes.len() {
        assert_eq!(decode(&bytes[..n], START), Err(Error::Unavailable));
    }
}

#[test]
fn admission_requires_the_exact_command_and_cursor() {
    let command = StoryFlagCommand {
        cursor: ReactionCursor {
            position: 1,
            ..START
        },
        operation: 2,
        request: (1 << 53) + 1,
    };
    let reply = encode(Ok(command));
    assert_eq!(reply.len(), 45);
    assert_eq!(StoryFlagCommand::decode(&reply[1..]), Some(command));
    assert_eq!(command.check_echo(&reply), Ok(()));
    for offset in [1, 9, 17, 25, 33, 37] {
        let mut changed = reply.clone();
        changed[offset] ^= 1;
        assert_eq!(command.check_echo(&changed), Err(Error::OutcomeUnknown));
    }
    assert_eq!(command.check_echo(&[]), Err(Error::OutcomeUnknown));
    assert_eq!(
        command.check_echo(&encode::<StoryFlagCommand>(Err(Error::NotControlled))),
        Err(Error::NotControlled)
    );
    for invalid in [
        StoryFlagCommand {
            cursor: START,
            ..command
        },
        StoryFlagCommand {
            request: 0,
            ..command
        },
        StoryFlagCommand {
            operation: 3,
            ..command
        },
    ] {
        assert!(!invalid.valid());
        assert!(invalid.encode(&mut [0; 44]).is_none());
    }
}
