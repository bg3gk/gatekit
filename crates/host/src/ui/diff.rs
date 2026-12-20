use super::{Failure, Handle, Node, Snapshot};

const MAX_ENTRIES: usize = 64;
const MAX_KEY_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffStatus {
    Baseline,
    Changes { from_frame: u64, from_revision: u64 },
    SurfaceChanged,
    ChangeLimit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    Added,
    Removed,
    Replaced,
    Changed,
}

#[derive(Debug)]
pub struct Change<'a> {
    pub id: u64,
    pub kind: ChangeKind,
    pub previous_key: Option<&'a str>,
    pub key: Option<&'a str>,
    /// Removed controls cannot be addressed in the new snapshot.
    pub handle: Option<Handle>,
}

#[derive(Debug)]
pub struct Delta<'a> {
    pub frame: u64,
    pub revision: u64,
    pub status: DiffStatus,
    pub entries: Vec<Change<'a>>,
}

fn key(node: Option<&Node>) -> Option<&str> {
    node.and_then(|node| node.key.as_deref())
}

/// A reset carries no partial changes. A stale or inconsistent sample
/// cannot move the package's baseline.
pub(super) fn changes<'a>(
    previous: Option<&'a Snapshot>,
    new: &'a Snapshot,
) -> Result<Delta<'a>, Failure> {
    let reset = |status| {
        Ok(Delta {
            frame: new.frame,
            revision: new.revision,
            status,
            entries: Vec::new(),
        })
    };
    let Some(old) = previous else {
        return reset(DiffStatus::Baseline);
    };
    if old.provider == new.provider
        && old.authority == new.authority
        && old.surface.same_layout(&new.surface)
        && new.surface.generation < old.surface.generation
    {
        return Err(Failure::Stale);
    }
    if old.provider != new.provider || old.authority != new.authority || old.surface != new.surface
    {
        return reset(DiffStatus::SurfaceChanged);
    }
    old.validate_successor(new)?;
    let mut entries = Vec::new();
    let mut remaining = MAX_KEY_BYTES;
    // Replacements and removals retain their original numeric order. Additions
    // follow in their current numeric order, independent of provider iteration.
    for &id in old
        .nodes
        .keys()
        .chain(new.nodes.keys().filter(|id| !old.nodes.contains_key(id)))
    {
        let prior = old.nodes.get(&id);
        let current = new.nodes.get(&id);
        if prior == current {
            continue;
        }
        let kind = match (prior, current) {
            (None, Some(_)) => ChangeKind::Added,
            (Some(_), None) => ChangeKind::Removed,
            (Some(a), Some(b))
                if a.key != b.key
                    || a.role != b.role
                    || a.parent != b.parent
                    || a.command != b.command
                    || a.command_parameter != b.command_parameter
                    || a.parameter_binding != b.parameter_binding =>
            {
                ChangeKind::Replaced
            }
            (Some(_), Some(_)) => ChangeKind::Changed,
            _ => unreachable!("node ID belongs to at least one tree"),
        };
        let previous_key = key(prior);
        let key = key(current);
        let bytes = previous_key.map_or(0, str::len) + key.map_or(0, str::len);
        if entries.len() == MAX_ENTRIES || bytes > remaining {
            return reset(DiffStatus::ChangeLimit);
        }
        remaining -= bytes;
        entries.push(Change {
            id,
            kind,
            previous_key,
            key,
            handle: current.map(|_| new.handle(id)).transpose()?,
        });
    }
    Ok(Delta {
        frame: new.frame,
        revision: new.revision,
        status: DiffStatus::Changes {
            from_frame: old.frame,
            from_revision: old.revision,
        },
        entries,
    })
}
