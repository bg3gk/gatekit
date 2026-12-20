use super::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
struct Inventory(RefCell<BTreeMap<&'static str, String>>);
impl Game for Inventory {
    fn count(&self, template: &CStr, host: &CStr) -> Result<i32> {
        assert_eq!(host, HOST);
        Ok(i32::from(self.0.borrow().contains_key(guid(template)?)))
    }
    fn id(&self, op: Read, inputs: &[&CStr]) -> Result<CString> {
        for (&root, id) in self.0.borrow().iter() {
            match op {
                Read::FindItem if guid(inputs[0])? == root && inputs[1] == HOST => {
                    return Ok(CString::new(id.as_str()).unwrap());
                }
                Read::Template if guid(inputs[0])? == id => return Ok(CString::new(root).unwrap()),
                Read::Owner if guid(inputs[0])? == id => return Ok(HOST.into()),
                _ => (),
            }
        }
        Err("unexpected scroll operation")
    }
    fn command(&self, host: &CStr, action: Command<'_>) -> Result<()> {
        assert_eq!(host, HOST);
        let Command::Add(key) = action else {
            panic!("Never equip a scroll")
        };
        let root = ITEMS
            .iter()
            .map(|r| r.root())
            .find(|&id| Some(id) == guid(key).ok())
            .unwrap();
        let index = self.0.borrow().len() + 1;
        let id = format!("ab053ad8-79f7-459d-8e34-{index:012}");
        assert!(self.0.borrow_mut().insert(root, id).is_none());
        Ok(())
    }
}

#[test]
fn three_fixed_sets_and_the_original_revivify_cover_nine_distinct_scrolls() {
    let mut all = BTreeSet::from([Item::Revivify]);
    for selector in 1..=3 {
        let plan = scrolls(selector).unwrap();
        let api = Inventory::default();
        let (config, report) = baseline();
        let mut trial = Trial::arm(1, &config, &report, plan).unwrap();
        for &step in plan.steps {
            let role = step.item();
            assert!(all.insert(role));
            trial.advance(&api, HOST, &mut json!({})).unwrap();
            let signal = Signal {
                id: ADDED.handle(),
                actor: guid(HOST).unwrap().into(),
                item: api.0.borrow()[role.root()].clone(),
                template: Some(role.root().into()),
            };
            assert!(trial.event(&signal).unwrap());
            assert!(trial.phase == Phase::Verify && !trial.event(&signal).unwrap());
            let mut result = json!({});
            trial.advance(&api, HOST, &mut result).unwrap();
            assert_eq!(result["inventory"][role.root()], signal.item);
        }
        assert_eq!(trial.phase, Phase::Done);
        assert!(trial.advance(&api, HOST, &mut json!({})).is_err());
        assert_eq!(trial.verified.len(), plan.steps.len());
    }
    assert_eq!(all.len(), 9);
}
