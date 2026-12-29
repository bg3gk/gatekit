use super::*;

const WORLD: u64 = 37;
const GENERATION: u64 = 124;
const EXTENT: u64 = (2 << 32) | 1;

fn shot() -> Value {
    json!({"kind":"shot","event":"world.leave","deadline_ms":30_000})
}

fn later(than: u64) -> u64 {
    let start = Instant::now();
    loop {
        let t = timing::stamp();
        if t > than {
            return t;
        }
        assert!(start.elapsed() < Duration::from_secs(1));
    }
}

struct Fixture {
    producer: Publisher,
    source: Controls,
    queue: ObserverQueue,
}

fn no_submission(_: Request, _: Selection, _: Option<Event>) -> io::Result<Ticket> {
    panic!("unexpected submission")
}

impl Fixture {
    fn new() -> io::Result<Self> {
        let (producer, reader) = test_pair()?;
        assert!(producer.claim(GENERATION, 1).is_none());
        let session = format!("{:032x}", producer.channel.header().session);
        let source = Controls::new(Arc::new(Channel::connect(
            std::process::id(),
            producer.channel.header().birth,
            &session,
            "dx11",
            &producer.channel.descriptor(&session, "dx11"),
        )?))?;
        let mut queue = ObserverQueue::new(reader.controls()?);
        queue.pump(no_submission)?;
        source.initialize_world(WORLD);
        Ok(Self {
            producer,
            source,
            queue,
        })
    }

    fn admit(&mut self) -> io::Result<(String, Event, mpsc::Sender<io::Result<Value>>)> {
        let pending = self.source.prepare_for(shot(), WORLD)?;
        let token = pending.ticket();
        pending.submit()?;
        assert_eq!(self.source.status(&token)?["state"], "queued");
        let (tx, result) = mpsc::channel();
        let mut receiver = Some(result);
        let mut event = None;
        self.queue.pump(|req, sel, edge| {
            assert!(matches!(req, Request::Shot(None)));
            assert_eq!(sel.event.as_deref(), Some("world.leave"));
            event = edge;
            Ok(Ticket {
                id: "event".into(),
                accepted_unix_ms: 42,
                result: receiver.take().unwrap(),
            })
        })?;
        assert_eq!(self.source.status(&token)?["state"], "accepted");
        Ok((token, event.unwrap(), tx))
    }

    fn fire(&self) -> u64 {
        let source = later(self.producer.channel.slot(1).observed.load(Acquire));
        self.source.signal(Trigger::WorldLeave, WORLD, source);
        later(source);
        source
    }

    fn reserve(&self, event: &Event) -> io::Result<(Lease, u64)> {
        let lease = Lease::acquire(&self.queue.controls.0, 1, 0)?;
        let deadline = event.arm(&lease, EXTENT)?;
        Ok((lease, deadline))
    }
}

#[test]
fn armed_shot_wins_once_without_claiming_the_current_callback_or_starving_preview() -> io::Result<()>
{
    let mut f = Fixture::new()?;
    let (ticket, event, reply) = f.admit()?;
    let reader = event.receiver();
    let mut at = 0;
    let info = thread::scope(|scope| -> io::Result<Value> {
        let pending = scope.spawn(|| {
            reader.with_pixels(2, 1, Read::Event(&event), |pixels, meta| {
                assert_eq!(pixels, &[9; 8]);
                Ok(meta)
            })
        });
        let until = Instant::now() + Duration::from_secs(2);
        loop {
            let receipt = f.source.status(&ticket)?;
            if receipt["state"] == "armed" {
                assert_eq!(receipt["world"], WORLD);
                assert_eq!(receipt["surface_generation"], GENERATION);
                break;
            }
            assert!(Instant::now() < until);
            thread::yield_now();
        }
        let plane = Lease::acquire(&reader.0, 0, 0)?;
        plane.request(EXTENT, clock()? as i64);
        let running = f.producer.presentation();
        f.source.signal(Trigger::WorldLeave, WORLD - 1, clock()?);
        assert_eq!(f.source.status(&ticket)?["state"], "armed");
        at = f.fire();
        let ordinary = running.claim(GENERATION, 2, [0; 2]).unwrap();
        assert_eq!(ordinary.shared_index(), 0);
        ordinary.finish(json!({}), &[2; 8])?;
        drop(plane);
        let preview = Lease::acquire(&reader.0, 0, 0)?;
        preview.request(EXTENT, clock()? as i64);
        let selected = f.producer.claim(GENERATION, 3).unwrap();
        assert_eq!(selected.shared_index(), 1);
        selected.finish(json!({}), &[9; 8])?;
        let next = f.producer.claim(GENERATION, 4).unwrap();
        assert_eq!(next.shared_index(), 0);
        next.finish(json!({}), &[4; 8])?;
        assert!(f.producer.claim(GENERATION, 5).is_none());
        pending.join().unwrap()
    })?;
    assert_eq!(info["frame"], 3);
    assert_eq!(info["eligible_qpc_100ns"], at);
    let trigger = &info["trigger"];
    assert_eq!(trigger["world"], WORLD);
    assert_eq!(trigger["event_qpc_100ns"], at);
    assert!(trigger["submitted_qpc_100ns"].as_u64() <= trigger["armed_qpc_100ns"].as_u64());
    assert!(trigger["armed_through_qpc_100ns"].as_u64().unwrap() < at);
    assert!(info["source_qpc_100ns"].as_u64().unwrap() > at);
    reply
        .send(Ok(json!({"path":"shot.png","color":info})))
        .unwrap();
    f.queue.pump(no_submission)?;
    let status = f.source.status(&ticket)?;
    assert_eq!(status["state"], "published");
    assert_eq!(status["result"]["trigger"], *trigger);
    assert_eq!(status["result"]["frame"], 3);
    Ok(())
}

#[test]
fn unqualified_event_and_exhausted_serial_never_reserve_a_slot() -> io::Result<()> {
    let f = Fixture::new()?;
    for invalid in [
        json!({"kind":"gif","event":"world.leave"}),
        json!({"kind":"series","event":"world.leave"}),
        json!({"kind":"shot","event":"world.leave","presented":false}),
        json!({"kind":"shot","event":"world.leave","deadline_ms":30001}),
        json!({"kind":"shot","event":"world.leave","deadline_ms":0}),
        json!({"kind":"shot","event":"world.leave","generation":GENERATION+1}),
        json!({"kind":"shot","deadline_ms":300}),
    ] {
        assert!(f.source.prepare_for(invalid, WORLD).is_err());
    }
    assert!(f.source.prepare(shot()).is_err());
    assert!(f.source.prepare_for(shot(), WORLD + 1).is_err());
    f.producer.withdraw(GENERATION);
    assert!(f.source.prepare_for(shot(), WORLD).is_err());
    f.source.page().serial.store(FIRED - 8, Release);
    assert!(f.source.prepare(json!("shot")).is_err());
    assert_eq!(f.source.page().serial.load(Acquire), FIRED - 8);
    assert!(
        f.source
            .page()
            .commands
            .iter()
            .all(|c| c.tag.load(Acquire) == FREE)
    );
    Ok(())
}

#[test]
fn pending_event_cannot_follow_a_new_owner_or_a_later_world() -> io::Result<()> {
    for abort in 0..3 {
        let mut f = Fixture::new()?;
        let pending = f.source.prepare_for(shot(), WORLD)?;
        let ticket = pending.ticket();
        pending.submit()?;
        match abort {
            0 => f.source.revoke(),
            1 => f.source.enter_world(WORLD + 1),
            _ => f.source.signal(Trigger::WorldLeave, WORLD, clock()?),
        }
        f.queue.pump(no_submission)?;
        assert_eq!(f.source.status(&ticket)?["state"], "failed");
        assert_eq!(f.producer.channel.slot(1).state.load(Acquire), IDLE);
    }
    Ok(())
}

#[test]
fn no_replacement_after_revocation_late_signal_ambiguous_order_or_lost_surface() -> io::Result<()> {
    for cause in 0..10 {
        let mut f = Fixture::new()?;
        let (ticket, event, _reply) = f.admit()?;
        let (lease, deadline) = f.reserve(&event)?;
        assert_eq!(f.source.status(&ticket)?["state"], "armed");
        match cause {
            0 => f.producer.withdraw(GENERATION),
            1 => f.source.revoke(),
            2 => f.source.enter_world(WORLD + 1),
            3 => f.source.signal(Trigger::WorldLeave, WORLD, deadline),
            4 => f
                .source
                .signal(Trigger::WorldLeave, WORLD, event.edge().armed.load(Acquire)),
            5 => {
                let delayed = later(event.edge().armed.load(Acquire));
                assert!(f.producer.claim(GENERATION, 2).is_none());
                f.source.signal(Trigger::WorldLeave, WORLD, delayed);
                assert!(f.producer.claim(GENERATION, 3).is_none());
            }
            6 => {
                f.fire();
                drop(f.producer.presentation());
            }
            7 => {
                f.fire();
                assert!(f.producer.claim(GENERATION + 1, 2).is_none());
            }
            8 => {
                f.fire();
                drop(f.producer.claim(GENERATION, 2).unwrap());
            }
            _ => drop(f.queue),
        }
        assert!(event.wait(&lease, deadline).is_err());
        drop(lease);
        assert!(f.producer.claim(GENERATION + 1, 100).is_none());
        assert_eq!(f.producer.channel.slot(1).state.load(Acquire), IDLE);
    }
    Ok(())
}

#[test]
fn cancelled_event_does_not_release_an_in_flight_writer_or_consume_the_next_lease() -> io::Result<()>
{
    let mut f = Fixture::new()?;
    let (_, event, _reply) = f.admit()?;
    let (lease, deadline) = f.reserve(&event)?;
    let tagged = lease.slot().state.load(Acquire);
    f.fire();
    let writer = f.producer.claim(GENERATION, 2).unwrap();
    f.source.revoke();
    assert!(event.wait(&lease, deadline).is_err());
    drop(lease);
    assert!(Lease::acquire(&f.queue.controls.0, 1, 0).is_err());
    assert!(writer.finish(json!({}), &[7; 8]).is_err());
    let next = Lease::acquire(&f.queue.controls.0, 1, 0)?;
    next.request(EXTENT, clock()? as i64);
    assert!(!next.slot().transition(tagged, FIRED | clock()?));
    f.producer
        .claim(GENERATION, 3)
        .unwrap()
        .finish(json!({}), &[3; 8])?;
    Ok(())
}

#[test]
fn busy_plane_and_expiration_before_or_after_arming_release_without_fallback() -> io::Result<()> {
    let mut f = Fixture::new()?;
    let (_, event, _reply) = f.admit()?;
    let reader = event.receiver();
    let occupied = Lease::acquire(&reader.0, 1, 0)?;
    occupied.request(EXTENT, clock()? as i64);
    let result = reader.with_pixels(2, 1, Read::Event(&event), |_, _| Ok(()));
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::WouldBlock);
    drop(occupied);
    let prior = event.edge().submitted.swap(FIRED, AcqRel);
    assert!(f.reserve(&event).is_err());
    event.edge().submitted.store(prior, Release);
    let (lease, _) = f.reserve(&event)?;
    assert_eq!(
        event.wait(&lease, clock()?).unwrap_err().kind(),
        io::ErrorKind::TimedOut
    );
    drop(lease);
    assert_eq!(f.producer.channel.slot(1).state.load(Acquire), IDLE);
    Ok(())
}

#[test]
fn separate_host_view_wakes_the_waiter_even_without_another_callback() -> io::Result<()> {
    for fire in [false, true] {
        let mut f = Fixture::new()?;
        let (_, event, _) = f.admit()?;
        let (lease, _) = f.reserve(&event)?;
        let status = || unsafe { WaitForSingleObject(lease.signals().event.as_raw_handle(), 0) };
        assert_eq!(status(), WAIT_TIMEOUT);
        if fire {
            f.fire();
        } else {
            f.source.revoke();
        }
        assert_eq!(status(), WAIT_OBJECT_0);
        assert_eq!(status(), WAIT_TIMEOUT);
    }
    Ok(())
}

#[test]
fn first_connection_cannot_restore_a_retired_world() -> io::Result<()> {
    let (publisher, reader) = test_pair()?;
    assert!(publisher.claim(GENERATION, 1).is_none());
    let mut queue = ObserverQueue::new(reader.controls()?);
    queue.pump(no_submission)?;
    let source = Controls::new(publisher.channel)?;
    source.signal(Trigger::WorldLeave, WORLD, clock()?);
    source.initialize_world(WORLD);
    assert!(source.prepare_for(shot(), WORLD).is_err());
    source.enter_world(WORLD + 1);
    source.initialize_world(WORLD);
    assert!(source.prepare_for(shot(), WORLD + 1).is_ok());
    Ok(())
}
