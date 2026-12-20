use gatekit_host::{DispatchError, Host, Sample, Visibility};

struct Provider {
    sample: Sample,
    fault: Option<DispatchError>,
}

impl Visibility for Provider {
    fn sample(&self) -> Sample {
        self.sample
    }
    fn compare_write(&mut self, expected: Sample, visible: bool) -> Result<Sample, DispatchError> {
        if let Some(fault) = self.fault.take() {
            return Err(fault);
        }
        assert_eq!(expected, self.sample);
        self.sample = Sample {
            visible,
            revision: expected.revision + 1,
        };
        Ok(self.sample)
    }
}

fn initial() -> (Host, Provider) {
    (
        Host::new("fixture-card".into()),
        Provider {
            sample: Sample {
                visible: true,
                revision: 0,
            },
            fault: None,
        },
    )
}

#[test]
fn an_earlier_revision_cannot_acknowledge_a_new_lease() {
    struct StaleReply;
    impl Visibility for StaleReply {
        fn sample(&self) -> Sample {
            Sample {
                visible: true,
                revision: 9,
            }
        }
        fn compare_write(&mut self, _: Sample, visible: bool) -> Result<Sample, DispatchError> {
            Ok(Sample {
                visible,
                revision: 8,
            })
        }
    }
    let (mut host, _) = initial();
    let generation = host.load("a", false).unwrap();
    assert!(host.reconcile(&mut StaleReply, None).quarantine.is_some());
    assert!(host.unload("a", generation));
    assert!(host.reconcile(&mut StaleReply, None).submission.is_none());
}

#[test]
fn conflict_changes_rule_and_preserves_game_revision_on_release() {
    let (mut host, mut engine) = initial();
    let a = host.load("a", false).unwrap();
    let b = host.load("b", false).unwrap();
    let agreed = host.reconcile(&mut engine, None);
    assert_eq!(agreed.participants.len(), 2);
    assert_eq!(agreed.decision, Some(false));
    assert!(!agreed.observed.visible);
    let newer = host.load("b", true).unwrap();
    assert!(!host.unload("b", b));
    let conflict = host.reconcile(&mut engine, None);
    assert_eq!(conflict.card, agreed.card);
    assert_eq!(conflict.decision, None);
    assert!(conflict.observed.visible);
    let chosen = host.reconcile(&mut engine, Some("a"));
    assert_eq!(chosen.decision, Some(false));
    assert!(!chosen.observed.visible);
    // Same value, new writer. Comparing just the boolean would lose this edit.
    let changed = engine.compare_write(engine.sample, false).unwrap();
    assert!(host.unload("a", a));
    assert!(host.unload("b", newer));
    let released = host.reconcile(&mut engine, None);
    assert_eq!(released.observed, changed);
    assert!(released.submission.is_none() && released.release_superseded);
}

#[test]
fn ambiguous_completion_suspends_further_writes() {
    let (mut host, mut engine) = initial();
    host.load("a", false).unwrap();
    engine.fault = Some(DispatchError::UnknownCompletion("ack lost".into()));
    let first = host.reconcile(&mut engine, None);
    assert!(first.quarantine.is_some() && first.submission.unwrap().is_err());
    assert!(host.reconcile(&mut engine, None).submission.is_none());
}
