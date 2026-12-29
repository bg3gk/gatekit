use super::*;
use std::{
    cell::{Cell, RefCell},
    ops::Range,
};

struct Node {
    name: &'static str,
    kind: &'static str,
    children: Range<usize>,
    visible: bool,
    readable: bool,
}

fn node(name: &'static str, kind: &'static str, children: Range<usize>) -> Node {
    Node {
        name,
        kind,
        children,
        visible: true,
        readable: true,
    }
}

#[derive(Default)]
struct Model {
    nodes: Vec<Node>,
    visits: Cell<usize>,
    cookies: RefCell<Vec<usize>>,
}

#[derive(Clone, Copy)]
struct TestVisual<'a>(&'a Model, usize);

impl Visual for TestVisual<'_> {
    fn children(self) -> Result<impl ExactSizeIterator<Item = Option<Self>>> {
        Ok(self.0.nodes[self.1].children.clone().map(move |i| {
            self.0.visits.set(self.0.visits.get() + 1);
            self.0.nodes.get(i).map(|_| Self(self.0, i))
        }))
    }
    fn named(self, name: &str) -> Result<bool> {
        Ok(self.0.nodes[self.1].name == name)
    }
    fn role(self) -> Result<Option<&'static str>> {
        Ok(role(self.0.nodes[self.1].kind))
    }
    fn cookie(self) -> Result<u64> {
        self.0.cookies.borrow_mut().push(self.1);
        self.0.nodes[self.1]
            .readable
            .then_some(self.1 as u64)
            .ok_or(Error::Unavailable)
    }
    fn describe(
        self,
        key: UiKey,
        parent: Option<u64>,
        _: &mut usize,
        _: &mut bool,
    ) -> Result<UiNode> {
        let n = &self.0.nodes[self.1];
        Ok(UiNode {
            tab: None,
            field: None,
            key,
            parent,
            name: Some(n.name.to_owned()),
            type_name: Some(n.kind.to_owned()),
            role: if parent.is_none() {
                Some("surface")
            } else {
                self.role()?
            }
            .map(str::to_owned),
            children: Some(n.children.len() as u32),
            visibility: Some(UiVisibility::Visible),
            visible: Some(n.visible),
            enabled: None,
        })
    }
}

impl Model {
    fn find(&self, tree: &mut Tree, page: &str, name: &str, role: &str) -> UiBatch {
        self.visits.set(0);
        self.cookies.borrow_mut().clear();
        let filter = UiFind::new(page, name, role).unwrap();
        let query = UiQuery::Find(filter.clone());
        tree.begin(super::super::tests::EPOCH, 500, &query).unwrap();
        let mut batch = UiBatch {
            items: None,
            slot: None,
            revision: tree.revision,
            queue_micros: 0,
            ui_micros: 0,
            next: None,
            complete: true,
            nodes: vec![],
        };
        tree.search(TestVisual(self, 0), &filter, &mut batch)
            .unwrap();
        assert!(batch.valid(&query));
        batch
    }
}

#[test]
fn duplicate_pages_hidden_matches_and_role_filter_use_live_visual_paths() {
    let mut m = Model {
        nodes: vec![
            node("", "Grid", 1..4),
            node("Other", "Page", 100..10_000),
            node("Menu", "Page", 4..6),
            node("Menu", "Page", 6..7),
            node("Shared", "Button", 0..0),
            node("Shared", "Image", 0..0),
            node("Shared", "Custom", 0..0),
        ],
        ..Model::default()
    };
    m.nodes[4].visible = false;
    let mut tree = Tree::new();
    let one = m.find(&mut tree, "Menu", "Shared", "button");
    let hit = one.unique().unwrap().unwrap();
    assert_eq!(hit.visible, Some(false));
    assert_eq!(hit.visibility, Some(UiVisibility::Visible));
    assert_eq!(m.visits.get(), 6);
    assert_eq!(*m.cookies.borrow(), [2, 4]);
    let page = tree.issue(None, 1, 2).unwrap();
    assert_eq!(hit.key, tree.issue(Some(page.id), 0, 4).unwrap());
    let all = m.find(&mut tree, "Menu", "Shared", "");
    assert_eq!(all.unique(), Err(Error::Ambiguous));
    assert!(all.complete);
    assert_eq!(all.nodes.len(), 3);
    assert_eq!(all.nodes[0].key, hit.key);
    assert_ne!(all.nodes[0].parent, all.nodes[2].parent);
    assert_eq!(*m.cookies.borrow(), [2, 4, 5, 3, 6]);
    let pages = m.find(&mut tree, "", "Menu", "surface");
    assert_eq!(pages.nodes.len(), 2);
    assert_eq!(m.visits.get(), 3);
    assert_eq!(m.find(&mut tree, "Menu", "shared", "").unique(), Ok(None));
    assert!(m.cookies.borrow().is_empty());
    m.nodes[4].readable = false;
    assert_eq!(
        m.find(&mut tree, "Menu", "", "button").unique(),
        Err(Error::Capacity)
    );
}

#[test]
fn later_pages_are_examined_before_deep_branches_exhaust_the_budget() {
    let m = Model {
        nodes: vec![
            node("", "Grid", 1..3),
            node("Early", "Page", 3..4),
            node("Late", "Page", 4..5),
            node("Panel", "Grid", 5..1_000_000),
            node("Shared", "Button", 0..0),
        ],
        ..Model::default()
    };
    let mut tree = Tree::new();
    let partial = m.find(&mut tree, "", "Shared", "button");
    assert_eq!(partial.unique(), Err(Error::Capacity));
    assert_eq!(m.visits.get(), UI_FIND_MAX_VISITS);
    assert_eq!(*m.cookies.borrow(), [2, 4]);
    let full = m.find(&mut tree, "Late", "Shared", "button");
    assert_eq!(full.unique().unwrap(), Some(&partial.nodes[0]));
    assert_eq!(m.visits.get(), 3);
}

#[test]
fn null_slots_and_wide_panels_are_charged_before_fetch_and_cannot_prove_uniqueness() {
    let mut m = Model {
        nodes: vec![node("", "Grid", 1..1_000_000), node("First", "Page", 0..0)],
        ..Model::default()
    };
    let mut tree = Tree::new();
    let one = m.find(&mut tree, "", "First", "");
    assert_eq!(m.visits.get(), UI_FIND_MAX_VISITS);
    assert_eq!(one.nodes.len(), 1);
    assert_eq!(one.unique(), Err(Error::Capacity));
    m.nodes[0].children = 1..3;
    assert_eq!(
        m.find(&mut tree, "", "Missing", "").unique(),
        Err(Error::Capacity)
    );
    m.nodes
        .resize_with(UI_FIND_MAX_VISITS + 1, || node("", "Page", 0..0));
    m.nodes[0].children = 1..m.nodes.len();
    assert_eq!(m.find(&mut tree, "", "Missing", "").unique(), Ok(None));
    m.nodes[0].children.end += 1;
    assert_eq!(
        m.find(&mut tree, "", "Missing", "").unique(),
        Err(Error::Capacity)
    );
    assert_eq!(m.visits.get(), UI_FIND_MAX_VISITS);
}

#[test]
fn full_response_is_complete_only_when_no_additional_match_exists() {
    let mut m = Model::default();
    m.nodes
        .resize_with(UI_FIND_MAX_MATCHES + 2, || node("Match", "Page", 0..0));
    let mut tree = Tree::new();
    m.nodes[0].children = 1..UI_FIND_MAX_MATCHES + 1;
    assert!(m.find(&mut tree, "", "Match", "").complete);
    m.nodes[0].children.end += 1;
    let overflow = m.find(&mut tree, "", "Match", "");
    assert!(!overflow.complete);
    assert_eq!(overflow.nodes.len(), UI_FIND_MAX_MATCHES);
    assert_eq!(m.cookies.borrow().len(), UI_FIND_MAX_MATCHES);
    assert_eq!(overflow.unique(), Err(Error::Ambiguous));
}

#[test]
fn maximum_depth_keys_are_readable_and_reserve_rotates_before_partial_issuance() {
    let mut m = Model {
        nodes: (0..=DEPTH)
            .map(|i| node("", "Grid", i + 1..i + 2))
            .collect(),
        ..Model::default()
    };
    m.nodes[DEPTH] = node("Last", "Button", 0..0);
    let mut tree = Tree::new();
    let old = m
        .find(&mut tree, "", "Last", "")
        .unique()
        .unwrap()
        .unwrap()
        .key;
    assert_eq!(tree.route(old).unwrap().len(), DEPTH);
    while tree.routes.len() <= MAX_ROUTES - DEPTH * UI_FIND_MAX_MATCHES {
        let i = tree.routes.len();
        tree.issue(None, i as u32, i as u64).unwrap();
    }
    m.nodes[DEPTH].children = 1..2;
    let clipped = m.find(&mut tree, "", "Last", "");
    assert_eq!(clipped.unique(), Err(Error::Capacity));
    assert_eq!(m.visits.get(), DEPTH);
    assert_eq!(clipped.nodes[0].key.id, old.id);
    assert_ne!(clipped.nodes[0].key.generation, old.generation);
    assert!(matches!(tree.route(old), Err(Error::Stale)));
}
