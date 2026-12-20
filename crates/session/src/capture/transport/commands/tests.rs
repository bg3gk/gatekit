use super::*;

fn idle(_: Request, _: Selection, _: Option<Event>) -> io::Result<Ticket> {
    panic!("unexpected admission")
}

#[test]
fn completed_gif_preserves_exact_timestamps_in_the_control_receipt() -> io::Result<()> {
    let (renderer, observer) = test_pair()?;
    let controls = Controls::new(renderer.channel)?;
    let mut worker = ObserverQueue::new(observer.controls()?);
    worker.pump(idle)?;
    let op = controls.prepare(json!({"kind":"gif","duration_ms":5000,"fps":10}))?;
    let id = op.ticket();
    op.submit()?;
    const TIMESTAMP: u64 = (1 << 53) + 1;
    worker.pump(|request, _, _| {
        assert!(matches!(request, Request::Gif { .. }));
        let (tx, result) = mpsc::channel();
        tx.send(Ok(
            json!({"path":"clip.gif","frames":50,"error":null,"complete":true,
            "color":{"warning":null,"frame":5,"source_qpc_100ns":TIMESTAMP}}),
        ))
        .unwrap();
        Ok(Ticket {
            id: "ok".into(),
            accepted_unix_ms: 499,
            result,
        })
    })?;
    worker.pump(idle)?;
    let receipt = controls.status(&id)?;
    assert_eq!(
        receipt["result"]["source_qpc_100ns"].as_u64(),
        Some(TIMESTAMP)
    );
    assert_eq!(receipt["state"], "published");
    assert_eq!(receipt["result"]["complete"], true);
    assert!(receipt["result"].get("error").is_none());
    Ok(())
}

#[test]
fn selection_is_typed_and_never_supplies_a_path() {
    for invalid in [
        json!("movie"),
        json!({"kind":"shot","output":"foreign.png"}),
        json!({"kind":"gif","fps":0}),
        json!({"kind":"gif","duration_ms":61000}),
        json!({"kind":"gif","duration_ms":60000,"fps":100}),
        json!({"kind":"series","interval_ms":1}),
        json!({"kind":"series","count":3,"duration_ms":1000}),
        json!({"kind":"series","interval_ms":1000,"count":61}),
        json!({"kind":"series","interval_ms":0}),
        json!({"kind":"gif","generation":0}),
        json!({"kind":"shot","event":"ready"}),
        json!({"kind":"gif","layers":["game"]}),
        json!({"kind":"shot","fps":15}),
        json!({"kind":"shot","size":"1x0"}),
    ] {
        assert!(parse(invalid.clone()).is_err(), "{invalid}");
    }
    for valid in ["shot", "series", "gif"] {
        parse(json!(valid)).unwrap();
    }
    let (Request::Gif { fps, duration, .. }, _, _) =
        parse(json!({"kind":"gif","fps":10,"duration_ms":5000})).unwrap()
    else {
        panic!()
    };
    assert_eq!(fps, 10);
    assert_eq!(duration, Duration::from_secs(5));
}

#[test]
fn rollback_expiry_replacement_and_observer_loss() -> io::Result<()> {
    let (renderer, observer) = test_pair()?;
    let controls = Controls::new(renderer.channel)?;
    assert!(controls.prepare(json!("shot")).is_err());
    let mut worker = ObserverQueue::new(observer.controls()?);
    worker.pump(idle)?;
    let pending = controls.prepare(json!("series"))?;
    let ticket = pending.ticket();
    assert_eq!(controls.status(&ticket)?["state"], "prepared");
    worker.pump(idle)?;
    drop(pending);
    assert!(controls.status(&ticket).is_err());

    let a = controls.prepare(json!("shot"))?;
    let b = controls.prepare(json!("shot"))?;
    let r = controls.prepare(json!("gif"))?;
    assert!(controls.prepare(json!("shot")).is_err());
    assert!(controls.prepare(json!("series")).is_err());
    let expired = a.ticket();
    let slot = &controls.page().commands[a.index];
    a.submit()?;
    slot.expires.store(0, Release);
    worker.pump(idle)?;
    assert_eq!(controls.status(&expired)?["state"], "failed");
    drop(controls.prepare(json!("shot"))?);
    assert!(controls.status(&expired).is_err());
    let queued = b.ticket();
    b.submit()?;
    drop(worker);
    assert!(controls.status(&queued).is_err());
    assert!(r.submit().is_err());
    Ok(())
}

#[test]
fn separate_views_share_acknowledgement_and_the_bounded_receipt() -> io::Result<()> {
    let (renderer, observer) = test_pair()?;
    let controls = Controls::new(renderer.channel)?;
    let mut worker = ObserverQueue::new(observer.controls()?);
    worker.pump(idle)?;
    let op = controls.prepare(json!({"kind":"series","generation":8,"presented":true,
        "interval_ms":100,"duration_ms":5000,"size":"1280x720","gif":true}))?;
    let id = op.ticket();
    op.submit()?;
    assert_eq!(
        unsafe { WaitForSingleObject(worker.controls.0.commands.as_raw_handle(), 0) },
        WAIT_OBJECT_0
    );
    assert_eq!(controls.status(&id)?["state"], "queued");
    assert!(controls.status(&format!("a{}", &id[1..])).is_err());
    let (tx, rx) = mpsc::channel();
    let mut ticket = Some(Ticket {
        id: "x".into(),
        accepted_unix_ms: 38,
        result: rx,
    });
    worker.pump(|req, selection, _| {
        let Request::Series {
            size,
            interval,
            gif,
            ..
        } = req
        else {
            panic!()
        };
        assert!(gif && selection.presented);
        assert_eq!(selection.generation, Some(8));
        assert_eq!(size, Some("1280x720".parse().unwrap()));
        assert_eq!(interval, Duration::from_millis(100));
        Ok(ticket.take().unwrap())
    })?;
    assert_eq!(controls.status(&id)?["state"], "accepted");
    worker.pump(idle)?;
    tx.send(Ok(
        json!({"complete":false,"path":"series","error":"lost","samples":[5],
        "color":{"warning":"extended","frame":73},"missed_intervals":1,"count":15}),
    ))
    .unwrap();
    worker.pump(idle)?;
    let receipt = controls.status(&id)?;
    assert_eq!(receipt["state"], "published");
    assert_eq!(receipt["accepted_unix_ms"], 38);
    assert!(receipt["result"].get("samples").is_none());
    assert_eq!(receipt["result"]["frame"], 73);
    assert_eq!(receipt["result"]["warning"], "extended");
    assert_eq!(receipt["result"]["complete"], false);
    assert_eq!(receipt["result"]["missed_intervals"], 1);
    let replacement = controls.prepare(json!("gif"))?;
    assert!(controls.status(&id).is_err());
    let rejected = replacement.ticket();
    replacement.submit()?;
    worker.pump(|_, _, _| Err(io::Error::other("busy")))?;
    assert_eq!(controls.status(&rejected)?["state"], "failed");
    assert_eq!(controls.status(&rejected)?["error"], "busy");
    Ok(())
}
