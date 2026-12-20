use gatekit_host::ui::{fixture::Menu, *};
use std::collections::BTreeSet;

struct Frames(Snapshot);
impl Adapter for Frames {
    fn snapshot(&self) -> Result<Snapshot, Failure> {
        Ok(self.0.clone())
    }
    fn apply_checked(&mut self, _: &Handle, _: &str) -> Result<(), Failure> {
        panic!("Diff dispatched an action")
    }
}

fn read(session: &mut PackageSession, frames: &mut Frames) -> Result<DiffStatus, Failure> {
    let mut status = None;
    session.run(frames, |view| {
        status = Some(view.diff()?.status);
        Ok(PackageResult::Inspection(String::new()))
    })?;
    Ok(status.unwrap())
}
fn rebuild(frames: &mut Frames, nodes: Vec<Node>) {
    let t = &frames.0;
    frames.0 = Snapshot::new(
        t.surface.clone(),
        t.revision + 1,
        t.frame + 1,
        t.authority,
        None,
        nodes,
    )
    .unwrap();
}

#[test]
fn package_cursor_describes_base_and_mod_changes_and_resets_without_disclosing_siblings() {
    let mut frames = Frames(Menu::default().snapshot().unwrap());
    let mut a = PackageSession::new("reader".into(), 1, BTreeSet::new());
    let mut b = PackageSession::new("another".into(), 1, BTreeSet::new());
    assert_eq!(read(&mut a, &mut frames), Ok(DiffStatus::Baseline));
    let mut nodes: Vec<_> = frames.0.nodes().cloned().collect();
    nodes.iter_mut().find(|n| n.id == 2).unwrap().enabled = Some(false);
    nodes.iter_mut().find(|n| n.id == 4).unwrap().key = Some("mod.replacement".into());
    let mut extra = nodes[1].clone();
    extra.id = 5;
    extra.key = Some("base.added".into());
    nodes.push(extra);
    rebuild(&mut frames, nodes);
    assert_eq!(read(&mut b, &mut frames), Ok(DiffStatus::Baseline));
    a.run(&mut frames, |view| {
        Ok(PackageResult::Inspection(
            view.snapshot().surface.surface.clone(),
        ))
    })
    .unwrap();
    assert!(matches!(
        a.run(&mut frames, |view| {
            view.diff()?;
            Err(Failure::Cancelled)
        }),
        Err(Failure::Cancelled)
    ));
    a.run(&mut frames, |view| {
        let tree = view.snapshot();
        let delta = view.diff()?;
        assert_eq!(
            delta.status,
            DiffStatus::Changes {
                from_frame: 1,
                from_revision: 1
            }
        );
        assert_eq!((delta.frame, delta.revision), (2, 2));
        let [base, replaced, added] = delta.entries.as_slice() else {
            panic!()
        };
        assert_eq!((base.kind, base.id), (ChangeKind::Changed, 2));
        assert_eq!(
            tree.inspect(base.handle.as_ref().unwrap())?.enabled,
            Some(false)
        );
        assert_eq!((replaced.kind, replaced.id), (ChangeKind::Replaced, 4));
        assert_eq!(replaced.previous_key, Some("mod.journal"));
        assert_eq!(replaced.key, Some("mod.replacement"));
        assert_eq!(
            tree.inspect(replaced.handle.as_ref().unwrap())?
                .key
                .as_deref(),
            replaced.key
        );
        assert_eq!((added.kind, added.id), (ChangeKind::Added, 5));
        assert_eq!(added.key, Some("base.added"));
        assert!(added.previous_key.is_none());
        Ok(PackageResult::Inspection(String::new()))
    })
    .unwrap();
    let nodes = frames.0.nodes().filter(|n| n.id != 4).cloned().collect();
    rebuild(&mut frames, nodes);
    a.run(&mut frames, |view| {
        let delta = view.diff()?;
        let [removed] = delta.entries.as_slice() else {
            panic!()
        };
        assert_eq!(removed.kind, ChangeKind::Removed);
        assert!(removed.handle.is_none() && removed.key.is_none());
        assert_eq!(removed.previous_key, Some("mod.replacement"));
        Ok(PackageResult::Inspection(String::new()))
    })
    .unwrap();
    frames.0.surface.player += 1;
    assert_eq!(read(&mut a, &mut frames), Err(Failure::Stale));
    frames.0.surface.player -= 1;
    frames.0.surface.generation += 1;
    assert_eq!(read(&mut a, &mut frames), Ok(DiffStatus::SurfaceChanged));
    frames.0.surface.generation -= 1;
    assert_eq!(read(&mut a, &mut frames), Err(Failure::Stale));
    a.unload(frames.0.frame);
    assert_eq!(read(&mut a, &mut frames), Err(Failure::Cancelled));
}

#[test]
fn high_ids_and_revisions_are_exact_and_rejected_actions_leave_the_cursor_unchanged() {
    let base = Menu::default().snapshot().unwrap();
    let start = (1u64 << 53) + 1;
    let mut frames = Frames(
        Snapshot::new(
            base.surface.clone(),
            start,
            start,
            base.authority,
            None,
            base.nodes().cloned().collect(),
        )
        .unwrap(),
    );
    let mut session = PackageSession::new("reader".into(), 1, BTreeSet::new());
    assert_eq!(read(&mut session, &mut frames), Ok(DiffStatus::Baseline));
    let mut nodes: Vec<_> = frames.0.nodes().cloned().collect();
    let extra = Node {
        id: u64::MAX,
        key: Some("extra".into()),
        ..nodes[1].clone()
    };
    nodes.push(extra);
    rebuild(&mut frames, nodes);
    assert!(matches!(
        session.run(&mut frames, |view| {
            view.diff()?;
            let target = view.snapshot().handle(u64::MAX)?;
            Ok(PackageResult::Intent {
                target,
                action: "activate".into(),
                frames: 4,
                expected: Expected {
                    selector: Selector {
                        key: Some("result".into()),
                        ..Default::default()
                    },
                    state: State::Present,
                },
            })
        }),
        Err(Failure::Unsupported(_))
    ));
    session
        .run(&mut frames, |view| {
            let delta = view.diff()?;
            assert_eq!(
                delta.status,
                DiffStatus::Changes {
                    from_frame: start,
                    from_revision: start
                }
            );
            let [change] = delta.entries.as_slice() else {
                panic!()
            };
            assert_eq!(change.id, u64::MAX);
            assert_eq!(change.handle.as_ref().unwrap().id(), u64::MAX);
            Ok(PackageResult::Inspection(String::new()))
        })
        .unwrap();
}

#[test]
fn diff_overflow_and_out_of_order_reports_do_not_deliver_partial_changes() {
    let mut frames = Frames(Menu::default().snapshot().unwrap());
    let mut session = PackageSession::new("reader".into(), 1, BTreeSet::new());
    read(&mut session, &mut frames).unwrap();
    let mut nodes: Vec<_> = frames.0.nodes().cloned().collect();
    for id in 10..80 {
        let mut added = nodes[0].clone();
        added.id = id;
        nodes.push(added);
    }
    rebuild(&mut frames, nodes);
    session
        .run(&mut frames, |view| {
            let delta = view.diff()?;
            assert_eq!(delta.status, DiffStatus::ChangeLimit);
            assert!(delta.entries.is_empty());
            Ok(PackageResult::Inspection(String::new()))
        })
        .unwrap();
    frames.0.frame -= 1;
    assert_eq!(read(&mut session, &mut frames), Err(Failure::Stale));
    frames.0.frame += 1;
    assert_eq!(
        read(&mut session, &mut frames),
        Ok(DiffStatus::Changes {
            from_frame: 2,
            from_revision: 2
        })
    );
}

#[test]
fn byte_budget_resets_and_inconsistent_revision_cannot_advance_a_cursor() {
    let mut frames = Frames(Menu::default().snapshot().unwrap());
    let mut session = PackageSession::new("reader".into(), 1, BTreeSet::new());
    let mut nodes: Vec<_> = frames.0.nodes().cloned().collect();
    nodes[2].key = Some("a".repeat(9000));
    rebuild(&mut frames, nodes.clone());
    read(&mut session, &mut frames).unwrap();
    nodes[2].key = Some("b".repeat(9000));
    rebuild(&mut frames, nodes);
    frames.0.revision -= 1;
    assert_eq!(read(&mut session, &mut frames), Err(Failure::InvalidTree));
    frames.0.revision += 1;
    assert_eq!(read(&mut session, &mut frames), Ok(DiffStatus::ChangeLimit));
    frames.0.surface.surface = "sibling".into();
    assert_eq!(
        read(&mut session, &mut frames),
        Ok(DiffStatus::SurfaceChanged)
    );
}
