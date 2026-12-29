//! Set GATEKIT_HEALTH_SAMPLE to a compiled script that selects the hero,
//! starts a health watch and awaits changes in a loop. Only the selection
//! and publication inputs are synthetic. No synchronous log runs in a sample.
use super::*;
use std::hint::black_box;

fn prepare(tasks: &mut Tasks<'_>, bytes: &[u8]) -> HealthCursor {
    let key = tasks.reserve(None).unwrap();
    let started = Instant::now();
    let guest = wasm::Task::load(bytes).unwrap();
    let mut task = Task {
        guest: Some(guest),
        issued: key.generation,
        stream: None,
        info: Record::new(key, HERO.world, started.elapsed().as_micros()),
    };
    let selected = Controlled {
        world: HERO.world,
        player: 1,
        uuid: HERO.uuid,
        instance: HERO.instance,
        revision: 1,
        age_micros: 1,
    };
    let start = json!({"event":"Start","world":HERO.world.to_string(),"controlled":{"uuid":HERO.uuid,"instance":HERO.instance.to_string()}});
    for (input, expected, payload) in [
        (Resume::Event(start), sdk::INAPI_PARTY_CONTROLLED, vec![]),
        (
            reply(sdk::INAPI_PARTY_CONTROLLED, encode(Ok(selected))),
            sdk::INAPI_HEALTH_SUBSCRIBE,
            hero().to_vec(),
        ),
    ] {
        let data = task.guest.as_mut().unwrap().poll(&input.bytes()).unwrap();
        let Step::Inapi { args, .. } = serde_json::from_slice(&data).unwrap() else {
            panic!(
                "unexpected script input: {}",
                String::from_utf8_lossy(&data)
            );
        };
        assert_eq!(args, (expected, payload));
        task.info.polls += 1;
    }
    let initial = task.info.game.register(&hero(), subscribe).unwrap();
    let row = reply(
        sdk::INAPI_HEALTH_SUBSCRIBE,
        encode_health_update(Ok(Some(initial))),
    );
    task.poll(row, tasks.current, tasks.wake).unwrap();
    assert_eq!(task.info.status, Status::Pending);
    println!(
        "bytes={} load_us={} initial_polls={}",
        bytes.len(),
        task.info.load_us,
        task.info.polls
    );
    tasks.admit(task, None).unwrap();
    initial.cursor
}

fn report(name: &str, mut times: Vec<u64>) {
    times.sort_unstable();
    let n = times.len();
    println!(
        "{name} n={n} ns p50={} p95={} p99={} max={}",
        times[n / 2 - 1],
        times[n * 95 / 100 - 1],
        times[n * 99 / 100 - 1],
        times[n - 1]
    );
}

#[test]
#[ignore = "manual cost, set GATEKIT_HEALTH_SAMPLE to a compiled watch loop"]
fn health_cost() {
    let Some(file) = std::env::var_os("GATEKIT_HEALTH_SAMPLE") else {
        println!("No GATEKIT_HEALTH_SAMPLE. Skipping the compiled health benchmark.");
        return;
    };
    let bytes = std::fs::read(file).unwrap();
    let _table = TABLE.lock().unwrap();
    let current = AtomicU64::new(HERO.world);
    let wake = Wake::new().unwrap();
    let mut tasks = Tasks::new("fixture", &current, &wake);
    let cursor = prepare(&mut tasks, &bytes);
    let mut idle = Vec::with_capacity(10000);
    let mut total = Vec::with_capacity(1000);
    let mut guest = Vec::with_capacity(1000);
    let mut host = Vec::with_capacity(1000);
    let mut publish_ns = Vec::with_capacity(1000);
    let initial = wasm::metrics();
    let polls = tasks.live[0].info.polls;
    for _ in 0..10000 {
        let started = Instant::now();
        black_box(&mut tasks).pump(|_| panic!("empty poll"));
        idle.push(started.elapsed().as_nanos() as u64);
    }
    assert_eq!(wasm::metrics(), initial);
    assert_eq!(tasks.live[0].info.polls, polls);
    for i in 0..1050 {
        let before = wasm::metrics();
        let last = tasks.live[0].info.game.cost.delivery_ns;
        let started = Instant::now();
        assert_eq!(
            publish(cursor, Some(if i % 2 == 0 { 7 } else { 10 })),
            Ok(1)
        );
        let publication = started.elapsed().as_nanos() as u64;
        tasks.pump(|row| {
            black_box(row);
        });
        let info = &tasks.live[0].info;
        assert_eq!(info.polls, polls + i + 1);
        assert_eq!(info.game.cost.wakes, i + 1);
        assert_eq!(info.game.cost.updates, i + 1);
        if i >= 50 {
            let elapsed = info.game.cost.delivery_ns - last;
            let call = wasm::metrics().guest_ns - before.guest_ns;
            total.push(elapsed);
            guest.push(call);
            host.push(elapsed - call);
            publish_ns.push(publication);
        }
    }
    report("idle", idle);
    report("publish", publish_ns);
    report("delivery", total);
    report("wasmi_call", guest);
    report("host_without_call", host);
    let after = wasm::metrics();
    println!(
        "idle polls=0 wakes=1050 memory={} mean fuel={}",
        after.memory,
        (after.fuel - initial.fuel) / 1050
    );
}
