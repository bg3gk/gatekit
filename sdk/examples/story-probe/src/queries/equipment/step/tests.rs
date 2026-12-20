use super::*;
use crate::kit::Item;
use crate::queries::gear::dispatch;
use std::cell::{Cell, RefCell};

const HOST: &CStr = c"Actor_aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
const INSTANCE: &CStr = c"Shield_12345678-abcd-1234-5678-76543210abcd";

fn baseline() -> (Value, Value) {
    let mut config: Value = serde_json::from_slice(inventory::EXPERIMENT).unwrap();
    config["host"] = json!(guid(HOST).unwrap());
    let rows=ITEMS.map(|r|{
        let name=format!("{r:?}");
        let id=&config["initial_inventory"][&name];
        json!({"role":name,"template":r.root(),"actual":r.root(),"owner":config["host"],"count":u32::from(!id.is_null()),"instance":id})
    });
    (config, json!({"inventory":{"completed":true,"items":rows}}))
}

fn trial() -> Trial {
    let (config, report) = baseline();
    Trial::arm(1, &config, &report, SHIELD).unwrap()
}

mod pair;
mod scrolls;

fn event(id: u32) -> Signal {
    Signal {
        id,
        item: guid(INSTANCE).unwrap().into(),
        actor: guid(HOST).unwrap().into(),
        template: Some(Item::Shield.root().into()),
    }
}

#[derive(Default)]
struct Offline {
    count: Cell<i32>,
    calls: RefCell<Vec<u32>>,
    stale: Cell<bool>,
    mismatch: Cell<Option<Read>>,
}
impl Game for Offline {
    fn count(&self, _: &CStr, _: &CStr) -> Result<i32> {
        Ok(self.count.get())
    }
    fn id(&self, op: Read, inputs: &[&CStr]) -> Result<CString> {
        if self.mismatch.get() == Some(op) {
            return Ok(c"Wrong_11111111-2222-3333-4444-555555555555".into());
        }
        Ok(match op {
            Read::Owner => HOST.into(),
            Read::Template => CString::new(Item::Shield.root()).unwrap(),
            Read::FindItem => INSTANCE.into(),
            Read::EquippedItem => {
                assert_eq!(inputs, &[HOST, c"Melee Offhand Weapon"]);
                INSTANCE.into()
            }
            _ => return Err("unexpected query"),
        })
    }
    fn command(&self, actor: &CStr, action: Command<'_>) -> Result<()> {
        if self.stale.get() {
            return Err("world expired");
        }
        assert_eq!(actor, HOST);
        match action {
            Command::Add(template) => {
                assert_eq!(guid(template).unwrap(), Item::Shield.root());
                self.calls.borrow_mut().push(ADD.handle());
                self.count.set(self.count.get() + 1);
            }
            Command::Equip(item) => {
                assert_eq!(item, INSTANCE);
                self.calls.borrow_mut().push(EQUIP.handle());
            }
        }
        Ok(())
    }
}

#[test]
fn only_the_matching_original_inventory_can_arm() {
    let (config, report) = baseline();
    for field in [
        "inventory",
        "inventory/items/0",
        "inventory/items/1/instance",
        "inventory/items/1/owner",
        "inventory/completed",
    ] {
        let mut edited = report.clone();
        *edited.pointer_mut(&format!("/{field}")).unwrap() = Value::Null;
        assert!(Trial::arm(1, &config, &edited, SHIELD).is_err());
    }
    let mut edited = report;
    edited["inventory"]["items"][2]["count"] = json!(1);
    assert!(Trial::arm(1, &config, &edited, SHIELD).is_err());
}

#[test]
fn duplicate_or_unrelated_events_cannot_repeat_the_two_commands() {
    let mut t = trial();
    let api = Offline::default();
    let mut report = json!({});
    t.advance(&api, HOST, &mut report).unwrap();
    assert!(!t.phase.runnable());
    let mut other = event(ADDED.handle());
    other.template = Some(Item::Dagger.root().into());
    assert!(!t.event(&other).unwrap());
    assert!(!t.event(&event(EQUIPPED.handle())).unwrap());
    assert!(t.event(&event(ADDED.handle())).unwrap());
    assert!(!t.event(&event(ADDED.handle())).unwrap());
    t.advance(&api, HOST, &mut report).unwrap();
    assert!(!t.phase.runnable());
    assert!(t.event(&event(EQUIPPED.handle())).unwrap());
    assert!(!t.event(&event(EQUIPPED.handle())).unwrap());
    t.advance(&api, HOST, &mut report).unwrap();
    assert_eq!(report["melee_offhand"], guid(INSTANCE).unwrap());
    assert_eq!(t.phase, Phase::Done);
    assert!(t.advance(&api, HOST, &mut report).is_err());
    assert_eq!(api.calls.take(), [0x80000aa1, 0x80000281]);
}

#[test]
fn no_second_issue_on_a_bad_count_or_a_mismatched_owner_slot_or_instance() {
    for count in [-1, 1, 2] {
        let api = Offline::default();
        api.count.set(count);
        assert!(trial().advance(&api, HOST, &mut json!({})).is_err());
        assert!(api.calls.take().is_empty());
    }
    for op in [
        Read::FindItem,
        Read::Template,
        Read::Owner,
        Read::EquippedItem,
    ] {
        let api = Offline::default();
        let mut t = trial();
        let mut report = json!({});
        t.advance(&api, HOST, &mut report).unwrap();
        t.event(&event(ADDED.handle())).unwrap();
        if op == Read::EquippedItem {
            t.advance(&api, HOST, &mut report).unwrap();
            t.event(&event(EQUIPPED.handle())).unwrap();
        }
        api.mismatch.set(Some(op));
        assert!(t.advance(&api, HOST, &mut report).is_err());
        assert_eq!(
            api.calls.take().len(),
            if op == Read::EquippedItem { 2 } else { 1 }
        );
    }
    let api = Offline::default();
    api.stale.set(true);
    assert!(trial().advance(&api, HOST, &mut json!({})).is_err());
    assert!(api.calls.take().is_empty());
}

#[test]
fn event_copy_follows_the_chain_and_requires_external_uuid_values() {
    let names = [
        CString::new(Item::Shield.root()).unwrap(),
        INSTANCE.into(),
        HOST.into(),
    ];
    let mut nodes = [Node::default(); 4];
    let first = nodes.as_mut_ptr();
    for (i, node) in nodes.iter_mut().enumerate() {
        node.tag = [19, 5, 5, 4][i];
        node.external = 1;
        if i < 3 {
            node.value = names[i].as_ptr() as usize as u64;
            node.next = first.wrapping_add(i + 1);
        }
    }
    let result = signal(ADDED.handle(), first as usize).unwrap();
    assert_eq!(result.item, guid(INSTANCE).unwrap());
    assert_eq!(result.actor, guid(HOST).unwrap());
    assert_eq!(result.template.as_deref(), Some(Item::Shield.root()));
    nodes[1].external = 0;
    std::hint::black_box(&nodes);
    assert!(signal(ADDED.handle(), first as usize).is_err());
    nodes[1].external = 1;
    nodes[3].next = first;
    std::hint::black_box(&nodes);
    assert!(signal(ADDED.handle(), first as usize).is_err());
}

type DescriptorTrace = Vec<(u32, Vec<(u16, u64)>)>;
thread_local! {
    static TRACE:RefCell<DescriptorTrace>=const{RefCell::new(Vec::new())};
    static DESTROYED:Cell<usize>=const{Cell::new(0)};
}
unsafe extern "system" fn construct(node: *mut Node) -> *mut Node {
    node
}
unsafe extern "system" fn set_type(node: *mut Node, ty: u16) {
    unsafe {
        (*node).tag = ty;
    }
}
unsafe extern "system" fn destroy(node: *mut Node) {
    if unsafe { (*node).next.is_null() } {
        DESTROYED.set(DESTROYED.get() + 1);
    }
}
unsafe extern "system" fn set_string(node: *mut Node, s: *const u8) {
    let token = match unsafe { CStr::from_ptr(s.cast()) } {
        v if v == HOST => 10,
        v if v == INSTANCE => 11,
        _ => 12,
    };
    unsafe {
        (*node).value = token;
    }
}
unsafe extern "system" fn callback(handle: u32, mut node: *mut Node) -> u8 {
    let mut rows = vec![];
    while !node.is_null() && rows.len() < 6 {
        let n = unsafe { &*node };
        rows.push((n.tag, n.value));
        node = n.next;
    }
    TRACE.with_borrow_mut(|trace| trace.push((handle, rows)));
    1
}

#[test]
fn exact_command_descriptors_are_unlinked_and_retired() {
    let methods = Methods {
        query: callback,
        construct,
        destroy,
        set_type,
        set_string,
    };
    let template = CString::new(Item::Shield.root()).unwrap();
    dispatch(&methods, callback, HOST, Command::Add(&template)).unwrap();
    dispatch(&methods, callback, HOST, Command::Equip(INSTANCE)).unwrap();
    assert_eq!(
        TRACE.take(),
        vec![
            (0x80000aa1, vec![(21, 12), (5, 10), (1, 1), (1, 0)]),
            (0x80000281, vec![(6, 10), (7, 11), (1, 1), (1, 0), (1, 0)]),
        ]
    );
    assert_eq!(DESTROYED.take(), 9);
}
