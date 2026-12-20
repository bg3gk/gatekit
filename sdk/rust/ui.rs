//! Read-only, opt-in observation of controls shared by the game instance.
//! A provider supplies a complete sample from one synchronous traversal.
//! No node identifier, label or visible page authorizes an action.
crate::service! {
    pub mod observe {
        operation: "gatekit/ui.observe",
        generation: 1,
        side: "client",
        phase: "ui",
        description: "Observe shared UI nodes for one developer request. Each row carries the requested sample, a nonzero sample-local ID, parent ID (zero for root), UTF-8 role and key padded with zeros and visibility (0 unknown, 1 hidden, 2 visible). A single zero ID reports no root. The acknowledgement covers queue admission only.",
        request Control { sample:u64, id:u32, parent:u32, role:[u8;32], key:[u8;96], visible:u8 },
        response Queued { accepted:u8 }
    }
}

pub const LIMIT: usize = 256;

/// The service revision names an explicit sampling request. Query only at
/// an existing safe UI boundary. Never create an event or change game focus.
pub fn requested(client: crate::Client, previous: u64) -> Option<u64> {
    client
        .supports(crate::CAN_RESEARCH)
        .then(|| client.revision(observe::SERVICE))
        .flatten()
        .filter(|&revision| revision != 0 && revision != previous)
}

impl observe::Control {
    pub fn missing(sample: u64) -> Self {
        Self {
            sample,
            id: 0,
            parent: 0,
            role: [0; 32],
            key: [0; 96],
            visible: 0,
        }
    }

    /// Reject overlong identities instead of silently aliasing two controls.
    pub fn new(
        sample: u64,
        id: u32,
        parent: u32,
        role: &str,
        key: &str,
        visible: Option<bool>,
    ) -> Option<Self> {
        if sample == 0
            || id == 0
            || role.is_empty()
            || role.chars().chain(key.chars()).any(char::is_control)
        {
            return None;
        }
        let mut row = Self::missing(sample);
        row.id = id;
        row.parent = parent;
        row.role
            .get_mut(..role.len())?
            .copy_from_slice(role.as_bytes());
        row.key
            .get_mut(..key.len())?
            .copy_from_slice(key.as_bytes());
        row.visible = match visible {
            None => 0,
            Some(false) => 1,
            Some(true) => 2,
        };
        Some(row)
    }
}

/// Submit one bounded immutable observation. Successful queue admission is
/// final, including when the inspection session retires before delivery.
pub fn publish(client: crate::Client, rows: &[observe::Control]) -> bool {
    client.supports(crate::CAN_RESEARCH)
        && (1..=LIMIT).contains(&rows.len())
        && client
            .transform::<_, observe::Queued>(observe::SERVICE, rows)
            .is_some_and(|reply| reply.len() == rows.len() && reply.iter().all(|v| v.accepted == 1))
}

#[cfg(test)]
mod tests {
    use super::observe::Control;
    #[test]
    fn shared_ui_wire_is_bounded_and_exact() {
        let row = Control::new(9, 2, 1, "Page", "Персонаж", Some(true)).unwrap();
        let mut bytes = [0; Control::SIZE];
        row.encode(&mut bytes).unwrap();
        assert_eq!(Control::decode(&bytes), Some(row));
        assert!(Control::new(9, 1, 0, "Page", "a\0b", None).is_none());
        assert!(Control::new(9, 1, 0, "Page", &"ю".repeat(49), None).is_none());
        assert!(Control::new(0, 1, 0, "Page", "root", None).is_none());
    }
}
