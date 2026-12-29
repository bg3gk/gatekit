use super::*;

#[test]
fn console_rule_uses_the_same_point_as_installed_participants() {
    let rule = include_str!("../transform.txt").replace("\r\n", "\n");
    assert_eq!(rule.lines().next(), Some(":transform sample/rule"));
    let point = include_str!("../adjust.rs").replace("\r\n", "\n");
    assert!(
        rule.contains(point.trim()),
        "Update transform.txt from adjust.rs"
    );
}

#[test]
fn editable_provider_inlines_the_shared_contracts_and_tested_ledger() {
    // Console accepts one document. Keep its declarations in sync with
    // those used to build the independent native and Wasm consumers.
    let script = include_str!("../console.txt");
    assert_eq!(script.lines().next(), Some(":provider gatekit/reputation"));
    assert!(script.lines().map(|line| line.len() + 2).sum::<usize>() <= 16384);
    let text = script.replace("\r\n", "\n");
    for (source, start) in [
        (include_str!("../contracts.rs"), "service!"),
        (include_str!("../adjust.rs"), "service!"),
        (include_str!("../vote.rs"), "service!"),
        (include_str!("../state.rs"), "const INITIAL"),
        (include_str!("../lib.rs"), "fn controlled"),
    ] {
        // Skip imports, test modules and the package's custom fault fixtures.
        let body = &source[source.find(start).unwrap()..];
        let body = body
            .split("#[cfg(")
            .next()
            .unwrap()
            .trim()
            .replace("\r\n", "\n");
        assert!(text.contains(&body), "Update console.txt at {start}");
    }
}

fn accept(key: written::Target, fact: written::Fact, current: score::Score) -> Result<(), Error> {
    assert_eq!((key.uuid, key.instance), (fact.uuid, fact.instance));
    assert_eq!(
        (current.value, current.revision),
        (fact.value, fact.revision)
    );
    Ok(())
}

fn unexpected(_: written::Target, _: written::Fact, _: score::Score) -> Result<(), Error> {
    panic!("no write expected")
}

#[test]
fn later_changes_do_not_rewrite_the_first_receipt_or_its_contributor() {
    let mut ledger = Ledger::new(1);
    let first = request(HERO, 1);
    let replacement = Decision {
        reason: Reason::Replaced,
        value: 18,
        proposals: vec![Contribution {
            owner: "gatekit/favor".into(),
            token: 37,
            proposal: Proposal::Replace(18),
        }],
        ..original(12)
    };
    let ticket = ledger
        .finish("developer".into(), 7, first, HERO, replacement, accept)
        .unwrap();
    let second = change::Change {
        key: 2,
        revision: 1,
        ..first
    };
    ledger
        .finish("developer".into(), 8, second, HERO, original(12), accept)
        .unwrap();
    let historical = ledger.result(1).unwrap();
    let vote = ledger.vote(vote::Lookup { key: 1, index: 0 }).unwrap();
    assert_eq!(
        (historical.value, historical.revision, historical.votes),
        (18, 1, 1)
    );
    assert_eq!((vote.token, vote.kind, vote.value), (37, 1, 18));
    assert_eq!(ledger.read(HERO).unwrap().value, 30);
    assert_eq!(ledger.result(2).unwrap().votes, 0);
    let Start::Replay(replay) = ledger.start("developer", first, HERO).unwrap() else {
        panic!()
    };
    assert_eq!(replay, ticket);
}

const HERO: Target = Target {
    world: 1,
    uuid: [1; 16],
    instance: (1 << 60) + 3,
};
const OTHER: Target = Target {
    world: 1,
    uuid: [2; 16],
    instance: (1 << 60) + 4,
};

fn request(target: Target, key: u64) -> change::Change {
    change::Change {
        world: target.world,
        uuid: target.uuid,
        instance: target.instance,
        revision: 0,
        amount: 12,
        key,
    }
}

fn original(amount: i32) -> Decision {
    Decision {
        original: amount,
        value: amount,
        reason: Reason::Original,
        proposals: vec![],
    }
}

#[test]
fn replay_returns_the_same_ticket_without_reapplying_or_reopening_the_transform() {
    let mut ledger = Ledger::new(1);
    let req = request(HERO, 1);
    let first = ledger.read(HERO).unwrap();
    assert_eq!((first.value, first.revision), (0, 0));
    let Start::Resolve(snapshot) = ledger.start("console", req, HERO).unwrap() else {
        panic!()
    };
    assert_eq!((snapshot.original, snapshot.before), (12, 0));
    let ticket = ledger
        .finish("console".into(), 7, req, HERO, original(12), accept)
        .unwrap();
    let Start::Replay(again) = ledger.start("console", req, HERO).unwrap() else {
        panic!()
    };
    assert_eq!(again, ticket);
    assert!(matches!(
        ledger.start("developer", req, HERO),
        Err(Error::Conflict)
    ));
    assert!(matches!(
        ledger.start("console", change::Change { amount: 13, ..req }, HERO),
        Err(Error::Conflict)
    ));
    assert!(matches!(
        ledger.start("console", request(OTHER, 1), OTHER),
        Err(Error::Conflict)
    ));
    let receipt = ledger.result(1).unwrap();
    assert_eq!(
        (receipt.ticket, receipt.value, receipt.revision),
        (7, 12, 1)
    );
    assert_eq!(ledger.read(HERO).unwrap().value, 12);
}

#[test]
fn two_targets_keep_independent_revisions_even_if_a_handle_or_uuid_recurs() {
    let mut ledger = Ledger::new(1);
    ledger
        .finish(
            "console".into(),
            7,
            request(HERO, 1),
            HERO,
            original(12),
            accept,
        )
        .unwrap();
    for target in [
        OTHER,
        Target {
            instance: HERO.instance,
            ..OTHER
        },
        Target {
            instance: OTHER.instance,
            ..HERO
        },
    ] {
        let score = ledger.read(target).unwrap();
        assert_eq!((score.value, score.revision), (0, 0));
    }
    let req = change::Change {
        amount: -6,
        ..request(OTHER, 2)
    };
    ledger
        .finish("console".into(), 8, req, OTHER, original(-6), accept)
        .unwrap();
    assert_eq!(ledger.read(OTHER).unwrap().value, -6);
    assert_eq!(ledger.read(HERO).unwrap().value, 12);
}

#[test]
fn recheck_after_resolution_rejects_a_switch_a_new_world_and_a_competing_write() {
    let mut ledger = Ledger::new(1);
    let req = request(HERO, 1);
    ledger.start("console", req, HERO).unwrap();
    assert_eq!(
        ledger.finish("console".into(), 1, req, OTHER, original(12), unexpected),
        Err(Error::NotControlled)
    );
    let next = Target { world: 2, ..HERO };
    let mut another = Ledger::new(2);
    assert_eq!(
        another.finish("console".into(), 2, req, next, original(12), unexpected),
        Err(Error::Stale)
    );
    assert_eq!(another.read(next).unwrap().revision, 0);
    ledger
        .finish(
            "console".into(),
            3,
            request(HERO, 2),
            HERO,
            original(12),
            accept,
        )
        .unwrap();
    assert_eq!(
        ledger.finish("console".into(), 4, req, HERO, original(12), unexpected),
        Err(Error::Changed)
    );
    assert_eq!(ledger.read(HERO).unwrap().revision, 1);
    assert_eq!(ledger.result(1), Err(Error::Unavailable));
    assert_eq!(another.result(2), Err(Error::Unavailable));
}

#[test]
fn cancelled_and_invalid_proposals_leave_a_receipt_without_a_write() {
    let mut ledger = Ledger::new(1);
    for (key, reason, proposal, kind) in [
        (1, Reason::Cancelled, Proposal::Cancel, 2),
        (2, Reason::Invalid, Proposal::Invalid, 3),
    ] {
        let rejected = Decision {
            reason,
            proposals: vec![Contribution {
                owner: "example/mod".into(),
                token: 42,
                proposal,
            }],
            ..original(12)
        };
        ledger
            .finish(
                "console".into(),
                key,
                request(HERO, key),
                HERO,
                rejected,
                unexpected,
            )
            .unwrap();
        let outcome = ledger.result(key).unwrap();
        assert_eq!(
            (outcome.applied, outcome.reason, outcome.votes),
            (0, reason as u8, 1)
        );
        let recorded = ledger.vote(vote::Lookup { key, index: 0 }).unwrap();
        assert_eq!((recorded.token, recorded.kind), (42, kind));
        assert_eq!(&recorded.owner[..11], b"example/mod");
        assert_eq!(
            ledger.vote(vote::Lookup { key, index: 1 }),
            Err(Error::Invalid)
        );
    }
    assert_eq!(ledger.read(HERO).unwrap().revision, 0);
}

#[test]
fn signed_overflow_preserves_the_previous_write_and_reserves_the_new_key() {
    for (limit, amount) in [(i32::MAX, 1), (i32::MIN, -1)] {
        let mut ledger = Ledger::new(1);
        let first = change::Change {
            amount: limit,
            ..request(HERO, 1)
        };
        ledger
            .finish("console".into(), 1, first, HERO, original(limit), accept)
            .unwrap();
        let next = change::Change {
            revision: 1,
            amount,
            key: 2,
            ..first
        };
        ledger
            .finish(
                "console".into(),
                2,
                next,
                HERO,
                original(amount),
                unexpected,
            )
            .unwrap();
        let outcome = ledger.result(2).unwrap();
        assert_eq!(
            (
                outcome.applied,
                outcome.reason,
                outcome.value,
                outcome.revision
            ),
            (0, 5, limit, 1)
        );
        assert_eq!(ledger.read(HERO).unwrap().value, limit);
        assert!(matches!(
            ledger.start("console", next, HERO),
            Ok(Start::Replay(_))
        ));
    }
}

#[test]
fn a_rejected_staged_event_cannot_leave_a_score_or_a_successful_receipt() {
    let mut ledger = Ledger::new(1);
    let req = request(HERO, 1);
    assert_eq!(
        ledger.finish("developer".into(), 8, req, HERO, original(12), |_, _, _| {
            Err(Error::Busy)
        }),
        Err(Error::Busy)
    );
    let score = ledger.read(HERO).unwrap();
    assert_eq!((score.value, score.revision), (0, 0));
    assert_eq!(ledger.result(1), Err(Error::Unavailable));
    assert!(matches!(
        ledger.start("developer", req, HERO),
        Ok(Start::Resolve(_))
    ));
}

#[test]
fn full_vote_log_declines_before_staging_and_preserves_prior_evidence() {
    use gatekit_sdk::extensions::MAX_PROPOSALS;
    let mut ledger = Ledger::new(1);
    let owner = format!("a/{}01", "x-".repeat(62));
    let decision = Decision {
        proposals: (1..=MAX_PROPOSALS)
            .map(|token| Contribution {
                token: token as u64,
                owner: owner.clone(),
                proposal: Proposal::Abstain,
            })
            .collect(),
        ..original(12)
    };
    let count = (MAX_VOTES / MAX_PROPOSALS) as u64;
    for key in 1..=count {
        let req = change::Change {
            revision: key - 1,
            ..request(HERO, key)
        };
        ledger
            .finish(owner.clone(), key, req, HERO, decision.clone(), accept)
            .unwrap();
    }
    let next = change::Change {
        revision: count,
        ..request(HERO, count + 1)
    };
    assert_eq!(
        ledger.finish(owner.clone(), count + 1, next, HERO, decision, unexpected),
        Err(Error::Capacity)
    );
    assert_eq!(ledger.read(HERO).unwrap().revision, count);
    assert_eq!(ledger.result(count + 1), Err(Error::Unavailable));
    let last = ledger
        .vote(vote::Lookup {
            key: count,
            index: MAX_PROPOSALS as u32 - 1,
        })
        .unwrap();
    assert_eq!(last.owner, owner.as_bytes());
    assert_eq!(last.token, MAX_PROPOSALS as u64);
    assert_eq!(
        ledger.vote(vote::Lookup {
            key: 1,
            index: MAX_PROPOSALS as u32
        }),
        Err(Error::Invalid)
    );
    let replay = ledger
        .finish(
            owner.clone(),
            count + 1,
            request(HERO, 1),
            HERO,
            original(12),
            unexpected,
        )
        .unwrap();
    assert_eq!(replay.ticket, 1);
    ledger
        .finish(owner, count + 1, next, HERO, original(12), accept)
        .unwrap();
    assert_eq!(ledger.read(HERO).unwrap().revision, count + 1);
}

#[test]
fn full_ledger_preserves_old_receipts_and_emits_no_extra_facts() {
    let mut ledger = Ledger::new(1);
    let limit = MAX_CHANGES as u64;
    for key in 1..=limit {
        let req = change::Change {
            revision: key - 1,
            ..request(HERO, key)
        };
        ledger
            .finish("developer".into(), key, req, HERO, original(12), accept)
            .unwrap();
    }
    let full = change::Change {
        revision: limit,
        ..request(HERO, limit + 1)
    };
    assert_eq!(
        ledger.finish(
            "developer".into(),
            limit + 1,
            full,
            HERO,
            original(12),
            unexpected
        ),
        Err(Error::Capacity)
    );
    let first = ledger
        .finish(
            "developer".into(),
            limit + 2,
            request(HERO, 1),
            HERO,
            original(12),
            unexpected,
        )
        .unwrap();
    assert_eq!(first.ticket, 1);
    assert_eq!(ledger.read(HERO).unwrap().revision, limit);
    assert_eq!(ledger.result(limit + 1), Err(Error::Unavailable));
}

#[test]
fn discovery_associates_the_write_with_the_exact_score_query() {
    use crate::contracts::{SCORE, WRITTEN};
    let event = WRITTEN.schema();
    let score = SCORE.schema();
    assert_eq!(event.query.as_deref(), Some(&score));
    assert_eq!(event.request, score.request);
    assert_eq!(event.example, score.example);
    let encoded = event.encode().unwrap();
    let mut bytes = encoded.as_slice();
    assert_eq!(
        gatekit_sdk::extensions::Schema::decode(&mut bytes),
        Some(event)
    );
    assert!(bytes.is_empty());
}

#[test]
fn each_commit_including_zero_emits_once_and_replay_never_appends() {
    let mut ledger = Ledger::new(1);
    let mut facts = Vec::new();
    for (target, amount) in [
        (HERO, 12),
        (HERO, 12),
        (OTHER, 25),
        (HERO, 12),
        (HERO, 0),
        (HERO, -17),
    ] {
        let key = facts.len() as u64 + 1;
        let ticket = key + 100;
        let req = change::Change {
            amount,
            revision: ledger.read(target).unwrap().revision,
            ..request(target, key)
        };
        // Both deliveries reached resolution before either committed.
        for _ in 0..2 {
            assert!(matches!(
                ledger.start("console", req, target),
                Ok(Start::Resolve(_))
            ));
        }
        let first = ledger
            .finish(
                "console".into(),
                ticket,
                req,
                target,
                original(amount),
                |route, fact, current| {
                    accept(route, fact, current)?;
                    assert_eq!(
                        (fact.world, fact.uuid, fact.instance),
                        (target.world, target.uuid, target.instance)
                    );
                    assert_eq!((fact.ticket, fact.key), (ticket, key));
                    facts.push(fact);
                    Ok(())
                },
            )
            .unwrap();
        let replay = ledger
            .finish(
                "console".into(),
                ticket + 1000,
                req,
                target,
                original(amount),
                unexpected,
            )
            .unwrap();
        assert_eq!(first, replay);
        let outcome = ledger.result(key).unwrap();
        let fact = facts.last().unwrap();
        assert_eq!(
            (fact.before, fact.value, fact.revision, fact.ticket),
            (
                outcome.before,
                outcome.value,
                outcome.revision,
                outcome.ticket
            )
        );
        assert_eq!(ledger.read(target).unwrap().revision, fact.revision);
    }
    assert_eq!(facts.len(), 6);
    let writes: Vec<_> = facts
        .iter()
        .filter(|f| f.uuid == HERO.uuid)
        .map(|f| (f.before, f.value, f.revision))
        .collect();
    assert_eq!(
        writes,
        [
            (0, 12, 1),
            (12, 24, 2),
            (24, 36, 3),
            (36, 36, 4),
            (36, 19, 5)
        ]
    );
}

#[test]
fn provider_rechecks_control_and_replays_without_another_fact_or_transform() {
    use crate::{
        contracts::{CHANGE, READ, WRITTEN},
        publications,
        transform::ADJUST,
    };
    use gatekit_sdk::extensions::{
        Call,
        provider::{Reply, decode_catalog, decode_reply, encode_call},
    };

    let mut provider = publications();
    let schemas = decode_catalog(&provider.process(&[]).unwrap()).unwrap();
    let index = |schema| schemas.iter().position(|s| *s == schema).unwrap() as u8;
    let change = index(CHANGE.schema());
    let read = index(READ.schema());
    let adjust = index(ADJUST.schema());
    let written = index(WRITTEN.schema());
    let call = Call {
        world: HERO.world,
        id: u64::MAX,
        caller: "sample/client".into(),
    };
    let mut data = [0; change::Change::SIZE];
    request(HERO, 9).encode(&mut data).unwrap();
    let initial = encode_call(change, &call, Some(HERO), &data, None).unwrap();
    let first = provider.process(&initial).unwrap();
    let Some(Reply::Resolve { index, input }) = decode_reply(&schemas, change, &first) else {
        panic!("missing transform")
    };
    assert_eq!(index, adjust);
    assert_eq!(adjust::Snapshot::decode(input).unwrap().original, 12);
    assert!(decode_reply(&schemas, read, &first).is_none());
    assert!(decode_reply(&schemas, change, &first[..first.len() - 1]).is_none());

    let resume =
        |target| encode_call(change, &call, Some(target), &data, Some(&original(12))).unwrap();
    let stale = provider.process(&resume(OTHER)).unwrap();
    assert_eq!(
        decode_reply(&schemas, change, &stale),
        Some(Reply::Rejected(Error::NotControlled))
    );
    let query = encode_call(read, &call, Some(HERO), &[1], None).unwrap();
    let score = |bytes: Vec<u8>| read::Score::decode(&bytes[1..]).unwrap();
    assert_eq!(score(provider.process(&query).unwrap()).revision, 0);
    assert_eq!(provider.process(&initial).unwrap(), first);
    let reply = provider.process(&resume(HERO)).unwrap();
    let Some(Reply::Done {
        output,
        event: Some((source, payload)),
    }) = decode_reply(&schemas, change, &reply)
    else {
        panic!("expected one write")
    };
    assert_eq!(source, written);
    assert_eq!(output, call.id.to_le_bytes());
    let fact =
        written::Fact::decode(&payload[written::Target::SIZE..][..written::Fact::SIZE]).unwrap();
    assert_eq!((fact.ticket, fact.key, fact.value), (call.id, 9, 12));
    let retry = encode_call(
        change,
        &Call {
            id: 99,
            ..call.clone()
        },
        Some(HERO),
        &data,
        None,
    )
    .unwrap();
    let replay = provider.process(&retry).unwrap();
    assert_eq!(
        decode_reply(&schemas, change, &replay),
        Some(Reply::Done {
            output,
            event: None
        })
    );
    assert_eq!(score(provider.process(&query).unwrap()).revision, 1);
    let next = encode_call(
        read,
        &Call { world: 2, ..call },
        Some(Target { world: 2, ..HERO }),
        &[1],
        None,
    )
    .unwrap();
    let fresh = score(provider.process(&next).unwrap());
    assert_eq!((fresh.world, fresh.value, fresh.revision), (2, 0, 0));
}
