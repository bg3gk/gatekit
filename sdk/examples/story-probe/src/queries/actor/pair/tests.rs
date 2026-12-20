use super::*;
use std::cell::RefCell;

const ACTOR: &str = "10000001-aaaa-bbbb-cccc-123456789abc";
const BLADE: &str = "10000002-aaaa-bbbb-cccc-123456789abc";

fn trial() -> Trial {
    let (config, report) = super::super::tests::fixture();
    let mut t = Trial::arm(&config, &report, 27).unwrap();
    t.instance = Some(ACTOR.into());
    t.phase = Phase::Gear(Step::Give);
    t
}

fn signal(added: bool) -> gear::Signal {
    gear::Signal {
        actor: ACTOR.into(),
        item: BLADE.into(),
        template: added.then(|| Item::Dagger.root().into()),
        id: if added { ADDED } else { EQUIPPED }.handle(),
    }
}

struct Mock {
    trial: RefCell<Trial>,
    commands: RefCell<Vec<&'static str>>,
    displaced: bool,
}

impl Default for Mock {
    fn default() -> Self {
        Self {
            trial: RefCell::new(trial()),
            commands: RefCell::default(),
            displaced: false,
        }
    }
}

impl Game for Mock {
    fn count(&self, template: &CStr, actor: &CStr) -> Result<i32> {
        assert_eq!(template, key(Item::Dagger.root())?.as_c_str());
        assert_eq!(guid(actor)?, ACTOR);
        Ok(i32::from(!self.commands.borrow().is_empty()))
    }
    fn id(&self, op: Read, inputs: &[&CStr]) -> Result<CString> {
        let blade = key(BLADE)?;
        match op {
            Read::FindItem if guid(inputs[1])? == ACTOR => Ok(blade),
            Read::Template if inputs == [&*blade] => key(Item::Dagger.root()),
            Read::Owner if inputs == [&*blade] => key(ACTOR),
            Read::EquippedItem
                if guid(inputs[0])? == ACTOR && inputs[1] == c"Melee Main Weapon" =>
            {
                if self.displaced {
                    key(&self.trial.borrow().daggers.original)
                } else {
                    Ok(blade)
                }
            }
            _ => Err("unexpected query"),
        }
    }
    fn command(&self, actor: &CStr, action: Command) -> Result<()> {
        assert_eq!(guid(actor)?, ACTOR);
        let added = match action {
            Command::Add(root) => {
                assert_eq!(guid(root)?, Item::Dagger.root());
                true
            }
            Command::Equip(item) => {
                assert_eq!(guid(item)?, BLADE);
                false
            }
        };
        self.commands
            .borrow_mut()
            .push(if added { "add" } else { "equip" });
        // A synchronous event sees a published wait state. Repeated notices
        // must neither rewind the action nor issue it a second time.
        let mut t = self.trial.borrow_mut();
        assert!(t.item_signal(&signal(added))?);
        assert!(!t.item_signal(&signal(added))?);
        Ok(())
    }
}

impl Mock {
    fn step(&self, step: Step) -> Result<Value> {
        let snapshot = self.trial.borrow().clone();
        let mut report = json!({});
        snapshot.action(step, self, &mut report, |phase| {
            self.trial.borrow_mut().phase = phase;
            Ok(())
        })?;
        Ok(report)
    }
}

#[test]
fn one_dagger_only_for_the_returned_actor_even_with_synchronous_events() {
    let mut game = Mock::default();
    assert_eq!(game.step(Step::Give).unwrap()["count"], 0);
    assert!(game.step(Step::Give).is_err());
    assert_eq!(game.step(Step::Equip).unwrap()["instance"], BLADE);
    assert!(game.step(Step::Equip).is_err());
    game.displaced = true;
    assert!(game.step(Step::Check).is_err());
    game.displaced = false;
    let report = game.step(Step::Check).unwrap();
    assert_eq!(report["owner"], ACTOR);
    assert_eq!(report["melee_main"], BLADE);
    assert_eq!(game.trial.borrow().phase, Phase::Complete);
    assert_eq!(*game.commands.borrow(), ["add", "equip"]);
}

#[test]
fn refuse_the_hero_other_instances_and_preexisting_daggers() {
    let game = Mock::default();
    let mut t = trial();
    t.instance = Some(t.host.clone());
    assert!(
        t.action(Step::Give, &game, &mut Value::Null, |_| panic!())
            .is_err()
    );
    assert!(game.commands.borrow().is_empty());
    game.commands.borrow_mut().push("other");
    assert!(game.step(Step::Give).is_err());
    let mut t = trial();
    t.phase = Phase::Gear(Step::Added);
    let mut event = signal(true);
    event.actor = t.host.clone();
    assert!(t.item_signal(&event).is_err());
    event.actor = ACTOR.into();
    event.item = t.daggers.original.clone();
    assert!(t.item_signal(&event).is_err());
    assert!(t.item_signal(&signal(true)).unwrap());
    t.phase = Phase::Gear(Step::Equipped);
    let mut event = signal(false);
    event.actor = t.host.clone();
    assert!(t.item_signal(&event).is_err());
    event.item = t.daggers.original.clone();
    assert!(!t.item_signal(&event).unwrap());
}

#[test]
fn authorization_is_explicit_one_shot_and_cannot_cross_worlds() {
    let gate = Request::default();
    assert!(gate.authorize(1, 1).is_err());
    gate.world.store(1, Ordering::Release);
    assert!(gate.current().is_err());
    for (world, selector) in [(1, 0), (1, 2), (2, 1), (0, 1)] {
        assert!(gate.authorize(world, selector).is_err());
    }
    gate.authorize(1, 1).unwrap();
    assert!(gate.authorize(1, 1).is_err());
    gate.current().unwrap();
    gate.world.store(2, Ordering::Release);
    assert!(gate.current().is_err());
    assert!(gate.authorize(2, 1).is_err());
    let expired = Request::default();
    expired.world.store(1, Ordering::Release);
    expired
        .started
        .set(Instant::now() - Duration::from_secs(11))
        .unwrap();
    assert!(expired.current().is_err());
}
