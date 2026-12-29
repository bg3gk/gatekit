//! Independent SDK guests and an in-memory Host. No global developer session.
use super::*;
use gatekit_session::inspector::tasks::Key;
use wasm::{compile, supply};

static RULE: LazyLock<Vec<u8>> = LazyLock::new(|| compile("modifier_rule").unwrap());
static EDIT: LazyLock<Vec<u8>> = LazyLock::new(|| compile("modifier_edited").unwrap());
const OWNER: &str = "sample/rule";
const FIRST: Key = Key {
    id: 1,
    generation: 1,
};
const SECOND: Key = Key {
    generation: 2,
    ..FIRST
};

fn candidate(bytes: &[u8]) -> ScriptCandidate {
    ScriptCandidate::transform(bytes, OWNER).unwrap()
}

fn rules(f: &Fixture) -> Vec<Endpoint> {
    f.session
        .scripts
        .rules(1, f.handle("transform").token)
        .unwrap()
}

#[test]
#[ignore = "requires rustc with wasm32-unknown-unknown"]
fn admission_requires_one_enabled_rule_and_the_exact_live_contract() -> io::Result<()> {
    assert!(ScriptCandidate::transform(&streams::OWNER, OWNER).is_err());
    assert!(ScriptCandidate::transform(&compile("modifier_disabled")?, OWNER).is_err());
    assert!(ScriptCandidate::transform(&RULE, "bad namespace").is_err());
    let missing = Fixture::without_provider(None);
    let error = missing
        .session
        .publish_script(candidate(&RULE), FIRST, None, 1)
        .unwrap_err();
    assert!(
        error.to_string().contains("no matching provider"),
        "{error}"
    );
    assert!(!missing.session.script_active(FIRST));

    let f = Fixture::new();
    let action = f.handle("action");
    let original = catalog(f.session).unwrap();
    let taken = ScriptCandidate::transform(&RULE, "sample/a").unwrap();
    assert!(f.session.publish_script(taken, FIRST, None, 1).is_err());
    assert!(
        f.session
            .publish_script(candidate(&RULE), FIRST, None, 2)
            .is_err()
    );
    f.session.publish_script(candidate(&RULE), FIRST, None, 1)?;
    assert_eq!(f.execute(&action, None), Ok(18));
    let before = TRACE.take().unwrap();
    let incompatible = candidate(&compile("modifier_no_cancel")?);
    let error = f
        .session
        .publish_script(incompatible, SECOND, Some(FIRST), 1)
        .unwrap_err();
    assert!(error.to_string().contains("@1: schema mismatch"), "{error}");
    assert!(f.session.script_active(FIRST));
    assert_eq!(f.execute(&action, None), Ok(36));
    assert_eq!(TRACE.take().unwrap(), before);
    assert_eq!(catalog(f.session).unwrap(), original);
    f.session.scripts.cancel(FIRST)?;
    assert_eq!(f.execute(&action, None), Ok(48));
    Ok(())
}

#[test]
#[ignore = "requires rustc with wasm32-unknown-unknown"]
fn a_veto_is_reusable_but_traps_and_fuel_only_retire_the_faulty_rule() -> io::Result<()> {
    use wasmi::TrapCode::{OutOfFuel, UnreachableCodeReached};
    for (fault, expected, detail) in [
        (-1, UnreachableCodeReached, "unreachable"),
        (-2, OutOfFuel, "fuel"),
    ] {
        let f = Fixture::with_client(None, Some(&EDIT));
        let action = f.handle("action");
        let read = f.handle("query");
        let call = |amount| supply(&f, &action, amount);
        f.session.publish_script(candidate(&RULE), FIRST, None, 1)?;
        assert_eq!(call(-4), Err(Error::Conflict));
        let veto = TRACE.take().unwrap();
        assert_eq!(veto.reason, Reason::Cancelled);
        assert_eq!(veto.proposals[1].proposal, Proposal::Cancel);
        assert!(f.session.script_active(FIRST));
        assert_eq!(f.execute(&read, None), Ok(0));
        assert_eq!(call(fault), Err(Error::Conflict));
        assert_eq!(guest::metrics().last_trap, Some(expected));
        let failed = TRACE.take().unwrap();
        assert_eq!(failed.reason, Reason::Invalid);
        assert_eq!(failed.proposals[1].proposal, Proposal::Invalid);
        assert_eq!(f.execute(&read, None), Ok(0));
        // The next call can precede the task worker's cleanup pass.
        assert_eq!(call(12), Ok(8));
        assert_eq!(TRACE.take().unwrap().proposals, [veto.proposals[0].clone()]);
        let message = f.session.script_status(FIRST).unwrap_err();
        assert!(
            message.contains("Transform") && message.contains(detail),
            "{message}"
        );
        assert!(rules(&f).is_empty());
    }
    Ok(())
}

#[test]
#[ignore = "requires rustc with wasm32-unknown-unknown"]
fn standalone_point_accepts_only_the_bounded_number_of_scripts() -> io::Result<()> {
    let f = Fixture::setup(None, None, None, false, Shop::Standalone);
    let limit = crate::player::developer::TASK_READERS - 1;
    let action = f.handle("action");
    let key = |id: usize| Key {
        id: id as u64,
        generation: 1,
    };
    let publish = |id| {
        let owner = format!("sample/rule{id}");
        let candidate = ScriptCandidate::transform(&RULE, &owner).unwrap();
        f.session.publish_script(candidate, key(id), None, 1)
    };
    for id in 1..=limit {
        publish(id)?;
    }
    assert!(publish(limit + 1).is_err());
    assert_eq!(f.execute(&action, None), Ok(18));
    let decision = TRACE.take().unwrap();
    assert_eq!(decision.proposals.len(), limit);
    assert_eq!(decision.reason, Reason::Replaced);
    for id in 1..=limit {
        f.session.scripts.cancel(key(id))?;
    }
    assert_eq!(f.execute(&action, None), Ok(30));
    assert!(TRACE.take().unwrap().proposals.is_empty());
    Ok(())
}

#[test]
#[ignore = "requires rustc with wasm32-unknown-unknown"]
fn a_reload_or_new_world_does_not_adopt_the_rule() -> io::Result<()> {
    use crate::player::{reload::staged_guest, wasm::Guest};
    let f = Fixture::create(Some(&streams::OWNER));
    let old = f.handle("action");
    let point = f.handle("transform");
    f.session.publish_script(candidate(&RULE), FIRST, None, 1)?;
    assert_eq!(f.execute(&old, None), Ok(18));
    let replacement = Guest::load(&streams::OWNER, &f.provider.contracts)?;
    f.session.reload(staged_guest(f.provider, replacement, 1))?;
    assert_ne!(point.token, f.handle("transform").token);
    assert_eq!(f.execute(&old, None), Err(Error::Stale));
    let fresh = f.handle("action");
    assert_eq!(f.execute(&fresh, None), Ok(12));
    let message = f.session.script_status(FIRST).unwrap_err();
    assert!(message.contains("provider changed"), "{message}");
    let key = Key { id: 2, ..FIRST };
    f.session.publish_script(candidate(&RULE), key, None, 1)?;
    assert_eq!(f.execute(&fresh, None), Ok(30));
    f.session.leave(1)?;
    f.session.enter(2, Role::Host, None, vec![])?;
    assert!(!f.session.script_active(key));
    assert_eq!(f.execute(&fresh, None), Err(Error::Stale));
    assert_eq!(f.execute(&f.handle("action"), None), Ok(12));
    Ok(())
}

#[test]
#[ignore = "requires rustc with wasm32-unknown-unknown"]
fn one_rule_shares_the_snapshot_and_replaces_only_its_own_vote() -> io::Result<()> {
    for reversed in [true, false] {
        let f = Fixture::ordered(None, Some(&RULE), reversed);
        let action = f.handle("action");
        let invoke = || f.execute(&action, None);
        assert_eq!(invoke(), Ok(18));
        let baseline = TRACE.take().unwrap();
        f.session.publish_script(candidate(&RULE), FIRST, None, 1)?;
        assert_eq!(invoke(), Ok(36));
        let equal = TRACE.take().unwrap();
        assert_eq!(equal.reason, Reason::Replaced);
        assert_eq!(equal.proposals.len(), 2);
        assert_eq!(equal.proposals[0], baseline.proposals[0]);
        assert_eq!(equal.proposals[1].owner, OWNER);
        assert_eq!(equal.proposals[1].proposal, Proposal::Replace(18));

        initialize(f.second, join::<8>)?;
        assert_eq!(invoke(), Ok(48));
        let mixed = TRACE.take().unwrap();
        assert_eq!(mixed.reason, Reason::Conflict);
        assert_eq!(mixed.proposals.len(), 3);
        assert_eq!(mixed.proposals[1].owner, "sample/b");
        assert_eq!(mixed.proposals[1].proposal, Proposal::Replace(8));
        f.session
            .publish_script(candidate(&EDIT), SECOND, Some(FIRST), 1)?;
        assert!(f.session.scripts.cancel(FIRST).is_err());
        assert_eq!(invoke(), Ok(60));
        let edited = TRACE.take().unwrap();
        assert_eq!(edited.reason, Reason::Conflict);
        assert_eq!(edited.proposals.len(), 3);
        assert_eq!(edited.proposals[..2], mixed.proposals[..2]);
        assert_eq!(edited.proposals[2].owner, OWNER);
        assert_ne!(edited.proposals[2].token, mixed.proposals[2].token);
        assert_eq!(edited.proposals[2].proposal, Proposal::Replace(8));
        remove(f.first, edited.proposals[0].token).unwrap();
        assert_eq!(invoke(), Ok(68));
        assert_eq!(TRACE.take().unwrap().reason, Reason::Replaced);
        f.session.scripts.cancel(SECOND)?;
        assert_eq!(invoke(), Ok(76));
        assert_eq!(
            TRACE.take().unwrap().proposals,
            [mixed.proposals[1].clone()]
        );
        assert!(rules(&f).is_empty());
    }
    Ok(())
}

#[test]
#[ignore = "requires rustc with wasm32-unknown-unknown"]
fn a_busy_store_rejects_the_call_and_admission_lasts_through_commit() -> io::Result<()> {
    let f = Fixture::new();
    let session = f.session;
    let action = f.handle("action");
    session.publish_script(candidate(&RULE), FIRST, None, 1)?;
    let weak = {
        let rule = rules(&f).pop().unwrap();
        let Endpoint::Script(script) = &rule else {
            unreachable!()
        };
        let _busy = rule.guest().lock().unwrap();
        assert_eq!(f.execute(&action, None), Err(Error::Busy));
        assert_eq!(STOCKED.get(), 0);
        Arc::downgrade(script)
    };

    // Retain the invocation in the gap between Resolve and the provider's write.
    // The competing inspector has no guard on the Wasmi instance or directory.
    let (provider, operation) = lookup(session, &action.schema).unwrap();
    let invocation = Invocation {
        session,
        provider,
        operation,
        caller: None,
        point: OnceCell::new(),
        emitted: Cell::new(false),
        call: Call {
            world: 1,
            id: next_id().unwrap(),
            caller: "console".into(),
        },
    };
    let point = f.handle("transform");
    let resolve = || {
        transform::resolve(
            &invocation,
            &point.schema,
            point.token,
            &12i32.to_le_bytes(),
        )
    };
    assert_eq!(resolve().unwrap().value, 18);
    assert_eq!(resolve(), Err(Error::Busy));
    let edit = candidate(&EDIT);
    let (cancel, replace) = std::thread::spawn(move || {
        (
            session.scripts.cancel(FIRST),
            session.publish_script(edit, SECOND, Some(FIRST), 1),
        )
    })
    .join()
    .unwrap();
    for result in [cancel, replace] {
        assert!(result.unwrap_err().to_string().contains("serving a call"));
    }
    invocation.current().unwrap();
    drop(invocation);
    assert_eq!(f.execute(&action, None), Ok(18));
    session.scripts.cancel(FIRST)?;
    assert!(weak.upgrade().is_none());
    assert_eq!(f.execute(&action, None), Ok(30));
    Ok(())
}

#[test]
#[ignore = "release timing, requires rustc with wasm32-unknown-unknown"]
fn rule_cost() -> io::Result<()> {
    use std::time::Instant;

    fn report(phase: &str, mut ns: Vec<u128>) {
        ns.sort_unstable();
        let n = ns.len();
        let p = |percent: usize| ns[(n * percent).div_ceil(100) - 1];
        println!(
            "phase={phase} n={n} ns p50={} p95={} p99={} max={}",
            p(50),
            p(95),
            p(99),
            ns[n - 1]
        );
    }

    let f = Fixture::setup(Some(&streams::OWNER), None, None, false, Shop::Standalone);
    let action = f.handle("action");
    let mut quantity = 0;
    let mut calls = |samples: &mut Vec<_>, delta, record| {
        for _ in 0..20 {
            let start = Instant::now();
            let result = f.execute(&action, None);
            let ns = start.elapsed().as_nanos();
            quantity += delta;
            assert_eq!(result, Ok(quantity));
            if record {
                samples.push(ns);
            }
        }
    };
    let [
        mut prepare,
        mut publish,
        mut total,
        mut cancel,
        mut alone,
        mut with_rule,
    ] = std::array::from_fn(|_| Vec::new());
    println!("provider=wasm rule_bytes={} warmup_pairs=50", RULE.len());
    for id in 1..=550 {
        let record = id > 50;
        let key = Key { id, generation: 1 };
        if id % 2 == 0 {
            calls(&mut alone, 12, record);
        }
        let start = Instant::now();
        let rule = candidate(&RULE);
        let ready = Instant::now();
        f.session.publish_script(rule, key, None, 1)?;
        let active = Instant::now();
        calls(&mut with_rule, 18, record);
        let end = Instant::now();
        f.session.scripts.cancel(key)?;
        let removed = end.elapsed().as_nanos();
        if id % 2 != 0 {
            calls(&mut alone, 12, record);
        }
        if record {
            prepare.push((ready - start).as_nanos());
            publish.push((active - ready).as_nanos());
            total.push((active - start).as_nanos());
            cancel.push(removed);
        }
    }
    assert!(rules(&f).is_empty());
    report("prepare", prepare);
    report("publish", publish);
    report("register", total);
    report("cancel", cancel);
    report("action_alone", alone);
    report("action_with_rule", with_rule);
    Ok(())
}
