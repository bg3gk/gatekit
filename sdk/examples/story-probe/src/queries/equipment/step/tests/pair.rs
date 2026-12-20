use super::*;
use std::collections::BTreeSet;

const MAIN: &CStr = c"HandCrossbow_11111111-0000-1234-1234-0123456789ab";
const OFF: &CStr = c"HandCrossbow_1_22222222-1111-1234-1234-0123456789ab";

fn object(slot: Slot) -> &'static CStr {
    match slot {
        Slot::Main => MAIN,
        Slot::Off => OFF,
        Slot::Shield => INSTANCE,
        Slot::Inventory(_) => unreachable!(),
    }
}
fn label(slot: Slot) -> &'static CStr {
    match slot {
        Slot::Main => c"Ranged Main Weapon",
        Slot::Off => c"Ranged Offhand Weapon",
        Slot::Shield => c"Melee Offhand Weapon",
        Slot::Inventory(_) => unreachable!(),
    }
}

#[derive(Default)]
struct Session {
    added: RefCell<BTreeSet<Item>>,
    equipped: RefCell<Vec<Slot>>,
    displaced: Cell<Option<Slot>>,
}

impl Game for Session {
    fn count(&self, template: &CStr, host: &CStr) -> Result<i32> {
        assert_eq!(host, HOST);
        Ok(i32::from(
            self.added
                .borrow()
                .iter()
                .any(|i| i.root() == guid(template).unwrap()),
        ))
    }
    fn id(&self, op: Read, inputs: &[&CStr]) -> Result<CString> {
        for &slot in COMBINED.steps {
            let id = object(slot);
            let item = slot.item();
            if !self.added.borrow().contains(&item) {
                continue;
            }
            match op {
                Read::FindItem if guid(inputs[0])? == item.root() && inputs[1] == HOST => {
                    return Ok(id.into());
                }
                Read::Template if inputs == [id] => return Ok(CString::new(item.root()).unwrap()),
                Read::Owner if inputs == [id] => return Ok(HOST.into()),
                Read::EquippedItem
                    if inputs == [HOST, label(slot)] && self.equipped.borrow().contains(&slot) =>
                {
                    if self.displaced.get() == Some(slot) {
                        return Ok(c"Other_cccccccc-bbbb-cccc-dddd-eeeeeeeeeeee".into());
                    }
                    return Ok(id.into());
                }
                _ => (),
            }
        }
        Err("unknown actor, slot or instance")
    }
    fn command(&self, actor: &CStr, action: Command<'_>) -> Result<()> {
        assert_eq!(actor, HOST);
        let next = COMBINED.steps[self.equipped.borrow().len()];
        match action {
            Command::Add(template) => {
                assert_eq!(guid(template)?, next.item().root());
                assert!(self.added.borrow_mut().insert(next.item()));
            }
            Command::Equip(id) => {
                assert_eq!(id, object(next));
                assert!(self.added.borrow().contains(&next.item()));
                self.equipped.borrow_mut().push(next);
            }
        }
        Ok(())
    }
}

fn status(slot: Slot, added: bool) -> Signal {
    Signal {
        id: if added {
            ADDED.handle()
        } else {
            EQUIPPED.handle()
        },
        item: guid(object(slot)).unwrap().into(),
        actor: guid(HOST).unwrap().into(),
        template: added.then(|| slot.item().root().into()),
    }
}

fn equip(t: &mut Trial, game: &Session, slot: Slot) {
    assert_eq!(t.slot().unwrap(), slot);
    t.advance(game, HOST, &mut json!({})).unwrap();
    assert!(!t.event(&status(slot, false)).unwrap());
    assert!(t.event(&status(slot, true)).unwrap());
    assert!(!t.event(&status(slot, true)).unwrap());
    t.advance(game, HOST, &mut json!({})).unwrap();
    assert!(t.event(&status(slot, false)).unwrap());
    assert!(!t.event(&status(slot, false)).unwrap());
}

#[test]
fn rechecks_both_hands_before_and_after_adding_the_shield() {
    for plan in [CROSSBOWS, COMBINED] {
        let (config, report) = baseline();
        let mut t = Trial::arm(1, &config, &report, plan).unwrap();
        let game = Session::default();
        for (i, &slot) in plan.steps.iter().enumerate() {
            equip(&mut t, &game, slot);
            let mut evidence = json!({});
            t.advance(&game, HOST, &mut evidence).unwrap();
            for &prior in &plan.steps[..=i] {
                assert_eq!(evidence[prior.key()], guid(object(prior)).unwrap());
            }
        }
        assert_eq!(t.phase, Phase::Done);
        assert_eq!(game.equipped.take(), plan.steps);
        assert!(t.advance(&game, HOST, &mut json!({})).is_err());
    }
}

#[test]
fn prior_slot_change_prevents_any_further_grant_or_success() {
    for last in [1, 2, 3] {
        let (config, report) = baseline();
        let mut t = Trial::arm(1, &config, &report, COMBINED).unwrap();
        let game = Session::default();
        for &slot in &COMBINED.steps[..last] {
            equip(&mut t, &game, slot);
            if last == 3 && slot == Slot::Shield {
                break;
            }
            t.advance(&game, HOST, &mut json!({})).unwrap();
        }
        game.displaced
            .set(Some(if last == 1 { Slot::Main } else { Slot::Off }));
        assert_eq!(
            t.advance(&game, HOST, &mut json!({})),
            Err("wrong equipped item")
        );
        assert_eq!(game.added.borrow().len(), last);
        assert_ne!(t.phase, Phase::Done);
    }
}

#[test]
fn one_instance_cannot_fill_both_hands() {
    let (config, report) = baseline();
    let mut t = Trial::arm(1, &config, &report, CROSSBOWS).unwrap();
    let game = Session::default();
    equip(&mut t, &game, Slot::Main);
    t.advance(&game, HOST, &mut json!({})).unwrap();
    t.advance(&game, HOST, &mut json!({})).unwrap();
    let mut signal = status(Slot::Off, true);
    signal.item = guid(MAIN).unwrap().into();
    assert!(t.event(&signal).is_err());
    assert_eq!(game.equipped.take(), [Slot::Main]);
}
