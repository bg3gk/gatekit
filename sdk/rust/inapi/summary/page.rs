//! Stateless continuation of an addressed inspection. The summary itself
//! never needs to enumerate the providers beyond its preview.
use super::{Error, SummarySection, Target, sections};

/// Section limit per inspection, including unavailable publications.
pub const INSPECT_SECTIONS: usize = 2;

crate::__gatekit_record! {
    /// Keep this cursor with the exact target supplied to the first inspection.
    /// On `Changed`, discard the partial list and begin a new inspection.
    SectionCursor {
        /// Opaque fingerprint of the target and ordered registrations, not values.
        selection: u64,
        /// Number of registrations already visited.
        offset: u32,
    }
}

impl SectionCursor {
    const START: Self = Self {
        selection: 0,
        offset: 0,
    };

    /// Check for a selection and a nonzero offset on a section page boundary.
    pub fn valid(&self) -> bool {
        self.selection != 0
            && self.offset != 0
            && self.offset.is_multiple_of(INSPECT_SECTIONS as u32)
    }
}

crate::__gatekit_record! {
    #[doc(hidden)]
    InspectRequest { world: u64, uuid: [u8; 16], instance: u64, selection: u64, offset: u32 }
}

impl InspectRequest {
    pub fn new(target: Target, after: Option<SectionCursor>) -> Self {
        let cursor = after.unwrap_or(SectionCursor::START);
        Self {
            world: target.world,
            uuid: target.uuid,
            instance: target.instance,
            selection: cursor.selection,
            offset: cursor.offset,
        }
    }

    pub fn target(&self) -> Target {
        Target {
            world: self.world,
            uuid: self.uuid,
            instance: self.instance,
        }
    }

    pub fn after(&self) -> Option<SectionCursor> {
        let cursor = SectionCursor {
            selection: self.selection,
            offset: self.offset,
        };
        (cursor != SectionCursor::START).then_some(cursor)
    }

    pub fn valid(&self) -> bool {
        self.world != 0
            && self.uuid != [0; 16]
            && self.instance != 0
            && self.after().is_none_or(|cursor| cursor.valid())
    }
}

/// One independent page of latest publications. Values can change between
/// pages even when the same registrations remain active.
#[derive(Debug, PartialEq)]
pub struct SectionPage {
    pub sections: Vec<SummarySection>,
    /// Pass this to the next inspection. `None` means the list is complete.
    pub next: Option<SectionCursor>,
}

impl SectionPage {
    #[doc(hidden)]
    pub const MAX_BYTES: usize = SectionCursor::SIZE + 2 + INSPECT_SECTIONS * sections::ROW_BYTES;

    #[doc(hidden)]
    pub fn append(self, bytes: &mut Vec<u8>) -> Option<()> {
        if self.sections.len() > INSPECT_SECTIONS
            || self
                .next
                .is_some_and(|c| !c.valid() || self.sections.len() != INSPECT_SECTIONS)
        {
            return None;
        }
        let mut header = [0; SectionCursor::SIZE];
        self.next
            .unwrap_or(SectionCursor::START)
            .encode(&mut header)?;
        bytes.extend(header);
        // Always frame even a final empty page. A truncated reply must
        // never turn into a successful end of discovery.
        if self.sections.is_empty() {
            bytes.extend([0, 0]);
        } else {
            sections::append_sections(bytes, self.sections, None);
        }
        Some(())
    }

    #[doc(hidden)]
    pub fn parse(mut bytes: &[u8], after: Option<SectionCursor>) -> Option<Self> {
        if bytes.len() > Self::MAX_BYTES || after.is_some_and(|c| !c.valid()) {
            return None;
        }
        let cursor = SectionCursor::decode(bytes.split_off(..SectionCursor::SIZE)?)?;
        let next = (cursor != SectionCursor::START).then_some(cursor);
        if bytes == [0, 0] && after.is_none() && next.is_none() {
            return Some(Self {
                sections: vec![],
                next,
            });
        }
        let count = *bytes.first()? as usize;
        if !(1..=INSPECT_SECTIONS).contains(&count) {
            return None;
        }
        if let Some(next) = next {
            let offset = after.map_or(0, |c| c.offset).checked_add(count as u32)?;
            if !next.valid()
                || next.offset != offset
                || count != INSPECT_SECTIONS
                || after.is_some_and(|c| c.selection != next.selection)
            {
                return None;
            }
        }
        let (sections, error) = sections::parse_sections(bytes, true)?;
        // Unlike a summary preview, a continuation cannot skip a damaged
        // entry and still claim to have enumerated all registrations.
        if error.is_some()
            || sections.iter().enumerate().any(|(i, row)| {
                sections[..i].iter().any(|r| r.token == row.token)
                    || (row.revision == 0 && row.age_micros != 0)
                    || !matches!(
                        row.value,
                        Ok(_) | Err(Error::Busy | Error::Stale | Error::Unavailable)
                    )
            })
        {
            return None;
        }
        Some(Self { sections, next })
    }
}
