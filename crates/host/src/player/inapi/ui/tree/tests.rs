use super::*;

pub(super) const EPOCH: Epoch = Epoch {
    scope: Scope {
        world: 0,
        binding: 1,
    },
    collection: 7,
    changes: 8,
};

#[test]
fn a_rebound_tab_cannot_reuse_authority_from_the_same_visual() {
    let (mut tree, root, visual) = pair();
    let mut previous = visual;
    for identity in [
        TabIdentity::fixture(1, 5, 6),
        TabIdentity::fixture(2, 5, 6),
        TabIdentity::fixture(2, 7, 6),
        TabIdentity::fixture(2, 7, 8),
    ] {
        let key = tree.issue_tab(root.id, 3, 22, identity.clone()).unwrap();
        assert_ne!(key, previous);
        assert!(matches!(tree.route(previous), Err(Error::Stale)));
        assert_eq!(tree.issue_tab(root.id, 3, 22, identity).unwrap(), key);
        assert_eq!(tree.issue(Some(root.id), 3, 22).unwrap(), key);
        previous = key;
    }
    tree.issue(None, 2, 99).unwrap();
    assert!(matches!(tree.route(previous), Err(Error::Stale)));
}

pub(super) fn pair() -> (Tree, UiKey, UiKey) {
    let mut tree = Tree::new();
    tree.begin(EPOCH, 500, &UiQuery::Surfaces).unwrap();
    let root = tree.issue(None, 2, 11).unwrap();
    let leaf = tree.issue(Some(root.id), 3, 22).unwrap();
    (tree, root, leaf)
}

#[test]
fn repeated_read_rechecks_every_member_and_never_adopts_reused_storage() {
    let (mut tree, root, leaf) = pair();
    let follow = |tree: &mut Tree, root_token, leaf_token| {
        tree.follow(leaf, 42, |node, index| match (node, index) {
            (42, 2) => Ok((71, root_token)),
            (71, 3) => Ok((85, leaf_token)),
            _ => panic!("wrong visual route"),
        })
    };
    assert_eq!(follow(&mut tree, 11, 22), Ok((85, Some(root.id))));
    tree.begin(EPOCH, 500, &UiQuery::Read { key: leaf })
        .unwrap();
    assert_eq!(follow(&mut tree, 11, 22), Ok((85, Some(root.id))));
    assert_eq!(follow(&mut tree, 11, 23), Err(Error::Stale));
    assert_eq!(follow(&mut tree, 11, 22), Err(Error::Stale));
    let replacement = tree.issue(Some(root.id), 3, 23).unwrap();
    assert_ne!(leaf, replacement);
    let (mut tree, _, _) = pair();
    assert_eq!(follow(&mut tree, 12, 22), Err(Error::Stale));
    assert!(matches!(tree.route(root), Err(Error::Stale)));
}

#[test]
fn page_reopened_between_requests_or_replaced_during_a_world_transition() {
    for epoch in [
        Epoch {
            changes: EPOCH.changes + 2,
            ..EPOCH
        },
        Epoch {
            collection: 8,
            ..EPOCH
        },
        Epoch {
            scope: Scope {
                world: 1,
                ..EPOCH.scope
            },
            ..EPOCH
        },
        Epoch {
            scope: Scope {
                binding: 2,
                ..EPOCH.scope
            },
            ..EPOCH
        },
    ] {
        let (mut tree, root, leaf) = pair();
        tree.begin(epoch, 500, &UiQuery::Surfaces).unwrap();
        let next = tree.issue(None, 2, 11).unwrap();
        assert_eq!(next.id, root.id);
        assert_ne!(next.generation, root.generation);
        assert!(matches!(tree.route(leaf), Err(Error::Stale)));
    }
}

#[test]
fn removal_retires_descendants_but_busy_does_not_claim_removal() {
    let (mut tree, root, leaf) = pair();
    assert_eq!(
        tree.follow(leaf, 0, |_, _| Err(Error::Busy)),
        Err(Error::Busy)
    );
    assert!(tree.route(leaf).is_ok());
    assert_eq!(
        tree.follow(leaf, 0, |_, _| Err(Error::Stale)),
        Err(Error::Stale)
    );
    assert!(tree.route(root).is_err());
    assert!(tree.route(leaf).is_err());
    let (mut tree, root, leaf) = pair();
    assert_ne!(root, tree.issue(None, 2, 77).unwrap());
    assert!(tree.route(leaf).is_err());
    assert_ne!(root, tree.issue(None, 2, 11).unwrap());
}

#[test]
fn bounded_routes_rotate_before_reusing_any_local_id() {
    let (mut tree, root, _) = pair();
    for i in 2..MAX_ROUTES {
        tree.issue(Some(root.id), i as u32, 100 + i as u64).unwrap();
    }
    assert_eq!(tree.issue(None, 1, 2), Err(Error::Capacity));
    tree.begin(EPOCH, 500, &UiQuery::Read { key: root })
        .unwrap();
    assert!(tree.route(root).is_ok());
    tree.begin(EPOCH, 500, &UiQuery::Surfaces).unwrap();
    assert!(tree.routes.is_empty());
    assert!(tree.positions.is_empty());
    assert!(tree.route(root).is_err());
    let mut parent = None;
    for i in 0..=DEPTH {
        let key = tree.issue(parent, 0, i as u64 + 1).unwrap();
        if i == DEPTH {
            assert!(matches!(tree.route(key), Err(Error::Capacity)));
        }
        parent = Some(key.id);
    }
    tree.revision = u64::MAX;
    assert_eq!(
        tree.begin(EPOCH, 500, &UiQuery::Surfaces),
        Err(Error::Capacity)
    );
}
