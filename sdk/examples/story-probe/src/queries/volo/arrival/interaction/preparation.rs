//! Prepare the fixed surgical branch only between the ordinary release
//! and the separate operation request. The only recovery is a fresh load.
use super::*;
use sha2::{Digest, Sha256};

fn apply(methods: &Methods, command: Query, id: &str) -> Result<()> {
    if !RESEARCH.iter().any(|(_, key)| id == *key) {
        return Err("unexpected research flag");
    }
    let key = CString::new(id).map_err(|_| "invalid flag key")?;
    let null = CString::new(GLOBAL).map_err(|_| "invalid global object")?;
    // Outside a dialog, with normal FlagSet events when the value changes.
    // A successful return is never evidence that the new value is visible.
    Arguments::new(methods).invoke(
        command,
        SET_FLAG.handle(),
        SET_FLAG.types(),
        &[
            Input::Text(&key),
            Input::Text(&null),
            Input::Integer(0),
            Input::Integer(1),
        ],
    )?;
    Ok(())
}

// Keep stable fields in the fingerprint. In particular, compare both actor
// records, their positions, the exact inventory, dialog reads and StartON.
fn snapshot(row: &Value) -> Result<([i32; 3], String)> {
    let mut copy = json!({"host":row["host"],"pair":row["pair"],"dialogs":row["dialogs"]});
    let flags = &mut copy["pair"]["conditions"]["flags"];
    let mut values = [0; 3];
    for (index, (name, _)) in RESEARCH
        .into_iter()
        .chain([conversation::START])
        .enumerate()
    {
        let value = &mut flags[name]["value"];
        values[index] = value
            .as_i64()
            .filter(|n| matches!(n, 0 | 1))
            .ok_or("missing flag read")? as i32;
        if index < 2 {
            *value = json!(0);
        }
    }
    // The normal preflight derives readiness for the unprepared state.
    // Its inputs (including control and reservations) remain in the hash.
    copy["pair"]["ready"] = Value::Null;
    let bytes = serde_json::to_vec(&copy).map_err(|_| "invalid preparation state")?;
    Ok((values, format!("{:x}", Sha256::digest(&bytes))))
}

fn prepare(
    report: &mut Value,
    initial: &str,
    mut observe: impl FnMut() -> Result<([i32; 3], String)>,
    mut set: impl FnMut(&str) -> Result<()>,
) -> Result<()> {
    report["baseline"] = json!(initial);
    report["changes"] = json!([]);
    for (i, (_, id)) in RESEARCH.into_iter().enumerate() {
        let mut want = [i as i32, 0, 0];
        let changes = report["changes"]
            .as_array_mut()
            .ok_or("invalid preparation journal")?;
        changes.push(json!({"id":id,"object":GLOBAL,"dialog_instance":0,"notify":1}));
        let change = &mut changes[i];
        let (before, hash) = observe()?;
        change["before"] = json!(before);
        change["before_sha256"] = json!(hash);
        if before != want || hash != initial {
            return Err("changed state before flag request");
        }
        change["attempt"] = json!(true);
        set(id)?;
        change["returned"] = json!(true);
        let (after, hash) = observe()?;
        change["after"] = json!(after);
        change["after_sha256"] = json!(hash);
        want[i] = 1;
        if after != want || hash != initial {
            return Err("unconfirmed state after flag request");
        }
    }
    Ok(())
}

pub(super) fn run(
    probe: &Probe,
    scope: Scope,
    methods: &Methods,
    hero: &CStr,
    current: impl Fn() -> Result<()> + Copy,
    row: &mut Value,
) -> Result<()> {
    let ([0, 0, 0], initial) = snapshot(row)? else {
        return Err("unexpected initial research state");
    };
    let report = &mut row["preparation"];
    *report = json!({});
    for sig in [FLAG_NAME, GET_FLAG, SET_FLAG] {
        current()?;
        report["rows"][sig.name()] = target(probe, scope, sig)?;
    }
    prepare(
        report,
        &initial,
        || {
            current()?;
            let mut sample = json!({"host":{}});
            let host = &mut sample["host"];
            let actual = inspect(methods, current, host)?;
            if guid(&actual)? != guid(hero)? {
                return Err("changed hero during preparation");
            }
            inventory::sample(true, 1, methods, current, hero, host);
            inventory::baseline(&probe.experiment.with_scrolls()?, host, |_| false)?;
            sample["dialogs"] = resources::sample(methods, hero, |op| {
                current()?;
                target(probe, scope, op).map(drop)
            })?;
            pair(methods, current, hero, &mut sample, false)?;
            current()?;
            snapshot(&sample)
        },
        |id| {
            current()?;
            target(probe, scope, SET_FLAG)?;
            let command = call(&probe.session, scope, SET_FLAG)?;
            current()?;
            apply(methods, command, id)?;
            current()
        },
    )?;
    current()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queries::volo::arrival::tests::{methods, releases};

    unsafe extern "system" fn verify(id: u32, first: *mut Node) -> u8 {
        if id != 0x80000f11 || first.is_null() {
            return 0;
        }
        let nodes = unsafe { std::slice::from_raw_parts(first, 4) };
        let tag = nodes.iter().map(|n| n.tag);
        if !tag.eq([16, 5, 1, 1])
            || !nodes[..3]
                .iter()
                .enumerate()
                .all(|(i, n)| n.next == first.wrapping_add(i + 1))
            || !nodes[3].next.is_null()
            || nodes[2].value != 0
            || nodes[3].value != 1
            || nodes[..2].iter().any(|n| n.value == 0)
        {
            return 0;
        }
        let arg = |i: usize| unsafe { CStr::from_ptr(nodes[i].value as *const _) };
        u8::from(
            RESEARCH
                .get(releases() / 4)
                .is_some_and(|(_, key)| arg(0).to_bytes() == key.as_bytes())
                && arg(1) == c"NULL_00000000-0000-0000-0000-000000000000",
        )
    }

    #[test]
    fn own_only_two_global_flag_commands_with_exact_types_and_numeric_arguments() {
        let methods = methods(verify);
        assert!(apply(&methods, verify, conversation::START.1).is_err());
        assert_eq!(releases(), 0);
        for (_, key) in RESEARCH {
            apply(&methods, verify, key).unwrap();
        }
        assert_eq!(releases(), 8);
        assert_eq!(apply(&methods, verify, RESEARCH[1].1), Err(DECLINED));
        assert_eq!(releases(), 12);
    }

    #[test]
    fn two_commands_need_four_independent_reads_and_stable_participants() {
        for failure in 0..=4 {
            let mut observations = [[0, 0, 0], [1, 0, 0], [1, 0, 0], [1, 1, 0]]
                .into_iter()
                .enumerate();
            let mut sent = Vec::new();
            let mut evidence = json!({});
            let proof = prepare(
                &mut evidence,
                "same",
                || {
                    let (i, values) = observations.next().unwrap();
                    Ok((values, if i == failure { "changed" } else { "same" }.into()))
                },
                |key| {
                    sent.push(key.to_owned());
                    Ok(())
                },
            );
            assert_eq!(sent.len(), failure.div_ceil(2));
            assert_eq!(proof.is_ok(), failure == 4);
            if failure == 4 {
                assert_eq!(sent, RESEARCH.map(|(_, key)| key));
                assert_eq!(evidence["changes"][1]["after"], json!([1, 1, 0]));
            }
        }
    }

    #[test]
    fn unchanged_value_wrong_scope_or_decline_stops_the_batch() {
        for after in [[0, 0, 0], [1, 0, 1], [1, 1, 0], [0, 1, 0]] {
            let mut reads = [[0, 0, 0], after].into_iter();
            let mut count = 0;
            assert!(
                prepare(
                    &mut json!({}),
                    "a",
                    || Ok((reads.next().unwrap(), "a".into())),
                    |_| {
                        count += 1;
                        Ok(())
                    }
                )
                .is_err()
            );
            assert_eq!(count, 1);
        }
        let mut evidence = json!({});
        assert!(
            prepare(
                &mut evidence,
                "a",
                || Ok(([0, 0, 0], "a".into())),
                |_| Err(DECLINED)
            )
            .is_err()
        );
        assert_eq!(evidence["changes"][0]["attempt"], true);
        assert!(evidence["changes"][0]["returned"].is_null());
    }
}
