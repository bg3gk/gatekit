use super::*;
use crate::player::world_tasks::scale::Tasks;
use std::os::windows::ffi::OsStrExt;
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

type Driver = unsafe extern "C" fn(u32, u64) -> u8;

fn driver(ctx: &Context) -> Driver {
    let filename = format!("{}.dll", gatekit_sdk::package_name(&ctx.id).unwrap());
    let wide: Vec<_> = ctx
        .root
        .join(filename)
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    // SAFETY: start pinned this exact package image. The fixture exports
    // drive with the Driver ABI and remains loaded through process exit.
    unsafe {
        let module = GetModuleHandleW(wide.as_ptr());
        assert!(!module.is_null());
        let address = GetProcAddress(module, c"drive".as_ptr().cast()).unwrap();
        std::mem::transmute::<unsafe extern "system" fn() -> isize, Driver>(address)
    }
}

fn publish(epoch: u64, starts: &mut [Instant]) -> usize {
    const DRIVER: &str = "native:scale/driver:1";
    let targets = SOURCE.access(DRIVER, |book| Ok(book.targets())).unwrap();
    for &target in &targets {
        let key = target.unwrap();
        let state = visibility::fixture((epoch % 2 == 1).then_some(UiVisibility::Hidden));
        SOURCE
            .access(DRIVER, |book| {
                book.bind(target)?;
                starts[key.id as usize - 1] = Instant::now();
                book.publish(&Ok(Some(Snapshot { key, state })));
                Ok(())
            })
            .unwrap();
    }
    targets.len()
}

fn properties(drivers: &[Driver], distinct: bool, burst: bool) -> Value {
    let n = drivers.len();
    let key = |i: usize| if distinct { i as u64 + 1 } else { 1 };
    let mut accepted = Vec::new();
    let mut refused = Vec::new();
    for (i, &run) in drivers.iter().enumerate() {
        // SAFETY: each driver has a live Client from package activation.
        match unsafe { run(0, key(i)) } {
            0 => accepted.push(i),
            status if status == Error::Busy as u8 || status == Error::Capacity as u8 => {
                refused.push((i, status))
            }
            other => panic!("watch {i}: {other}"),
        }
    }
    assert!(!accepted.is_empty());
    let mut starts = vec![Instant::now(); n];
    let mut samples = 0;
    let mut deliveries = vec![0usize; n];
    let rounds = if burst { 32 } else { 128 };
    let mut latency = Vec::with_capacity(n * rounds);
    let mut producer = Vec::with_capacity(rounds);
    for epoch in 0..rounds as u64 {
        let start = Instant::now();
        let sampled = publish(epoch, &mut starts);
        producer.push(ns(start));
        // A gap stops further sampling if there is no other reader.
        let idle = burst
            && accepted.len() == 1
            && epoch > crate::player::inapi::ui_watch::HISTORY as u64 + 1;
        assert_eq!(
            sampled,
            if distinct {
                accepted.len()
            } else {
                usize::from(!idle)
            }
        );
        samples += sampled;
        for &i in &accepted {
            if burst && i == 0 && epoch > 0 {
                continue;
            }
            assert_eq!(unsafe { drivers[i](1, epoch) }, 0, "next {i}/{epoch}");
            latency.push(ns(starts[key(i) as usize - 1]));
            deliveries[i] += 1;
        }
    }
    let mut gaps = vec![0usize; n];
    if burst {
        assert_eq!(unsafe { drivers[0](1, 1) }, Error::Changed as u8);
        gaps[0] += 1;
    }
    for &i in &accepted {
        assert_eq!(unsafe { drivers[i](2, 0) }, 0);
    }
    assert!(!SOURCE.requested());
    let retry = refused.first().map_or(0, |&(i, _)| i);
    let recovery = unsafe { drivers[retry](0, key(retry)) };
    if recovery == 0 {
        publish(0, &mut starts);
        assert_eq!(unsafe { drivers[retry](1, 0) }, 0);
        assert_eq!(unsafe { drivers[retry](2, 0) }, 0);
    }
    json!({
        "accepted":accepted.len(), "refused":refused, "samples":samples,
        "producer_ns":stats(producer), "receive_ns":stats(latency),
        "delivered":deliveries, "gaps":gaps, "retry":[retry,recovery]
    })
}

pub(super) fn native(contexts: &[&Context]) -> io::Result<Value> {
    let drivers: Vec<_> = contexts.iter().map(|ctx| driver(ctx)).collect();
    let live = player::LIVE.get().unwrap();
    let mut cases = json!({});
    for (index, mode) in ["shared", "distinct", "burst"].into_iter().enumerate() {
        let world = index as u64 + 1;
        let enter = Instant::now();
        live.enter(world, Role::Host, None, vec![])?;
        let enter_ns = ns(enter);
        let mut row = properties(&drivers, mode == "distinct", mode == "burst");
        let leave = Instant::now();
        live.leave(world)?;
        row["leave_ns"] = ns(leave).into();
        row["enter_ns"] = enter_ns.into();
        cases[mode] = row;
    }
    Ok(cases)
}

pub(super) fn wasm(contexts: &[&'static Context], fault: bool) -> io::Result<Value> {
    let live = player::LIVE.get().unwrap();
    let start = Instant::now();
    let mut tasks = Tasks::start(contexts)?;
    let session_ns = ns(start);
    let mut worlds = Vec::new();
    for world in [1, 2] {
        let enter = Instant::now();
        live.enter(world, Role::Host, None, vec![])?;
        let enter_ns = ns(enter);
        let start = Instant::now();
        let pending = tasks.enter(world);
        let start_ns = ns(start);
        let resident = memory();
        let mut updates = vec![0; contexts.len()];
        let mut samples = Vec::new();
        let mut latency = Vec::new();
        let mut slow = Vec::new();
        for edge in 1..=16 {
            let start = Instant::now();
            keyboard::publish_fixture(world, edge);
            samples.push(ns(start));
            for (i, n) in updates.iter_mut().enumerate() {
                let t = Instant::now();
                if tasks.deliver(i) {
                    latency.push(ns(start));
                    *n += 1;
                }
                if fault && i == 0 {
                    slow.push(ns(t));
                }
            }
        }
        assert_eq!(
            updates.iter().filter(|&&n| n == 16).count(),
            pending - usize::from(fault)
        );
        if fault {
            assert_eq!(updates[1], 0);
            assert_eq!(updates[2], 16);
        }
        let leave = Instant::now();
        live.leave(world)?;
        let leave_ns = ns(leave);
        let stop = Instant::now();
        assert_eq!(tasks.enter(0), 0);
        let retire_ns = ns(stop);
        assert!(!keyboard::SOURCE.requested());
        worlds.push(json!({
            "world":world, "pending":pending, "start_ns":start_ns, "resident":resident, "delivered":updates,
            "enter_ns":enter_ns, "leave_ns":leave_ns, "retire_ns":retire_ns, "slow_slot_ns":stats(slow),
            "producer_ns":stats(samples), "receive_ns":stats(latency)
        }));
    }
    let mut failures = Vec::new();
    for (i, ctx) in contexts.iter().enumerate() {
        let log = fs::read_to_string(ctx.home.join("plugin.log"))?;
        let lines: Vec<Value> = log
            .lines()
            .map(serde_json::from_str)
            .collect::<Result<_, _>>()?;
        assert_eq!(lines[0]["status"], "completed");
        assert_eq!(lines[0]["output"], "started");
        for line in lines {
            let status = line["status"].as_str().unwrap();
            if status.starts_with("failed:") {
                failures.push((i, status.to_owned()));
            }
        }
    }
    if fault {
        assert_eq!(failures.len(), 2);
    }
    let metrics = player::wasm::metrics();
    Ok(
        json!({"session_ns":session_ns, "session_completed":contexts.len(), "worlds":worlds, "failures":failures,
        "fuel":metrics.fuel, "guest_ns":metrics.guest_ns, "last_trap":format!("{:?}",metrics.last_trap)}),
    )
}
