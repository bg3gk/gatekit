//! Observe and edit Visibility on one realized Noesis element.
use super::*;
use crate::{
    INAPI_PROPERTY_EDIT, INAPI_PROPERTY_NEXT, INAPI_PROPERTY_READ, INAPI_PROPERTY_STATUS,
    INAPI_PROPERTY_STOP, INAPI_PROPERTY_WATCH,
};

/// One observation on the UI thread. Retain the entire row for an edit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UiProperty {
    pub key: UiKey,
    pub revision: u64,
    /// Resolved Visibility on this element. Ancestors, clipping and
    /// occlusion can still hide a Visible element.
    pub effective: UiVisibility,
    /// Local literal, if present. On an editable row, None means that
    /// restoration must clear the local value. A read-only row can also
    /// lack a literal because the property has an expression.
    pub local: Option<UiVisibility>,
    /// Host can accept an edit at sampling time and rechecks at dispatch.
    pub available: bool,
}

crate::__gatekit_record! {
    #[doc(hidden)]
    PropertyRow {
        generation: u64, id: u64, player: u32, revision: u64,
        effective: u8, local: u8, available: u8
    }
}

impl From<UiProperty> for PropertyRow {
    fn from(row: UiProperty) -> Self {
        Self {
            generation: row.key.generation,
            id: row.key.id,
            player: row.key.player,
            revision: row.revision,
            effective: UiVisibility::tag(Some(row.effective)),
            local: UiVisibility::tag(row.local),
            available: u8::from(row.available),
        }
    }
}

impl PropertyRow {
    pub fn property(self) -> Option<UiProperty> {
        let key = UiKey {
            generation: self.generation,
            id: self.id,
            player: self.player,
        };
        let effective = UiVisibility::parse(self.effective)??;
        let local = UiVisibility::parse(self.local)?;
        let available = match self.available {
            0 => false,
            1 if local.is_none_or(|value| value == effective) => true,
            _ => return None,
        };
        (key.valid() && self.revision != 0).then_some(UiProperty {
            key,
            revision: self.revision,
            effective,
            local,
            available,
        })
    }
}

impl Reply for PropertyRow {
    fn valid(&self) -> bool {
        self.property().is_some()
    }
}

#[doc(hidden)]
pub fn encode_property(result: Result<UiProperty, Error>) -> Vec<u8> {
    encode(result.map(PropertyRow::from))
}

crate::__gatekit_record! {
    #[doc(hidden)]
    PropertyEdit { expected: [u8; PropertyRow::SIZE], value: u8 }
}

impl PropertyEdit {
    pub fn edit(self) -> Option<(UiProperty, Option<UiVisibility>)> {
        Some((
            PropertyRow::decode(&self.expected)?.property()?,
            UiVisibility::parse(self.value)?,
        ))
    }

    fn input(row: UiProperty, value: Option<UiVisibility>) -> Result<[u8; Self::SIZE], Error> {
        let expected = PropertyRow::from(row);
        if !expected.valid() {
            return Err(Error::Invalid);
        }
        if !row.available {
            return Err(Error::Unavailable);
        }
        let mut bytes = [0; Self::SIZE];
        let mut edit = Self {
            expected: [0; PropertyRow::SIZE],
            value: UiVisibility::tag(value),
        };
        expected.encode(&mut edit.expected).ok_or(Error::Invalid)?;
        edit.encode(&mut bytes).ok_or(Error::Invalid)?;
        Ok(bytes)
    }
}

crate::__gatekit_record! {
    /// A subscription scoped to one key and one native package generation.
    #[must_use]
    UiPropertyWatch { id: u64 }
}
crate::__gatekit_record! {
    /// Receipt for a single property edit. Check dispatch and observe the result.
    #[must_use]
    UiPropertyTicket { id: u64 }
}
impl Reply for UiPropertyWatch {
    fn valid(&self) -> bool {
        self.id != 0
    }
}
impl Reply for UiPropertyTicket {
    fn valid(&self) -> bool {
        self.id != 0
    }
}

use super::ui::input_key;

impl Ui {
    /// Read Visibility on the keyboard Character Panel's HeaderDecor or
    /// read-only CharacterSheetPage. Requires a loaded world and one offline
    /// player. Host samples each requested key once per UI pass.
    /// On Busy, return to the game
    /// and collect with the same key on a later callback. On Stale,
    /// discover the current page again and discard the previous edit.
    pub fn property(&self, key: UiKey) -> Result<UiProperty, Error> {
        let row: PropertyRow = read(self.0, INAPI_PROPERTY_READ, &input_key(key)?)?;
        row.property()
            .filter(|row| row.key == key)
            .ok_or(Error::Stale)
    }

    /// Queue the initial observation and changes sampled by Host on the
    /// UI thread. Multiple changes between samples may merge. Keep one
    /// watch per key per package generation. Different keys are independent.
    /// Release each watch with [Self::stop_property].
    pub fn watch_property(&self, key: UiKey) -> Result<UiPropertyWatch, Error> {
        read(self.0, INAPI_PROPERTY_WATCH, &input_key(key)?)
    }

    /// Drain one observation. Busy means no delivery or contention.
    /// On Changed, release the subscription and establish a new baseline.
    pub fn next_property(&self, watch: UiPropertyWatch) -> Result<UiProperty, Error> {
        if !watch.valid() {
            return Err(Error::Invalid);
        }
        let row: PropertyRow = read(self.0, INAPI_PROPERTY_NEXT, &watch.id.to_le_bytes())?;
        row.property().ok_or(Error::Unavailable)
    }

    /// Release the subscription and its unread changes. Restore separately.
    pub fn stop_property(&self, watch: UiPropertyWatch) -> Result<(), Error> {
        if !watch.valid() {
            return Err(Error::Invalid);
        }
        let echo: UiPropertyWatch = read(self.0, INAPI_PROPERTY_STOP, &watch.id.to_le_bytes())?;
        (echo == watch).then_some(()).ok_or(Error::Stale)
    }

    /// Request a local Visibility literal, or clear it with None. Pass the
    /// last delivered editable row. Repeating its local value returns
    /// [Error::Invalid]. To restore, pass the observation of the
    /// applied change and the original row's local value. Abort on any
    /// intervening change. Never retry an uncertain submission.
    pub fn edit_property(
        &self,
        row: UiProperty,
        value: Option<UiVisibility>,
    ) -> Result<UiPropertyTicket, Error> {
        let input = PropertyEdit::input(row, value)?;
        let mut bytes = [0; 1 + UiPropertyTicket::SIZE];
        let reply = request(self.0, INAPI_PROPERTY_EDIT, &input, &mut bytes)
            .map_err(|_| Error::OutcomeUnknown)?;
        decode_fixed(reply).ok_or(Error::OutcomeUnknown)?
    }

    /// Check dispatch only. Verify the effect with [Self::next_property],
    /// [Self::property] and the visible page.
    pub fn property_status(&self, ticket: UiPropertyTicket) -> Result<UiDispatch, Error> {
        if !ticket.valid() {
            return Err(Error::Invalid);
        }
        let mut bytes = [0; 3];
        trade::decode_status(request(
            self.0,
            INAPI_PROPERTY_STATUS,
            &ticket.id.to_le_bytes(),
            &mut bytes,
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use UiVisibility::*;

    const ORIGINAL: UiProperty = UiProperty {
        key: UiKey {
            generation: 1 << 53,
            id: (1 << 53) + 1,
            player: 0,
        },
        revision: u64::MAX,
        effective: Visible,
        local: None,
        available: true,
    };

    #[test]
    fn restoring_a_default_and_restoring_a_literal_use_different_edits() {
        let hidden = UiProperty {
            revision: 7,
            local: Some(Hidden),
            effective: Hidden,
            ..ORIGINAL
        };
        for (tag, desired) in [None, Some(Visible), Some(Hidden), Some(Collapsed)]
            .into_iter()
            .enumerate()
        {
            let bytes = PropertyEdit::input(hidden, desired).unwrap();
            assert_eq!(bytes.len(), 32);
            assert_eq!(bytes[..20], input_key(hidden.key).unwrap());
            assert_eq!(bytes[20..28], 7u64.to_le_bytes());
            assert_eq!(bytes[28..], [2, 2, 1, tag as u8]);
            assert_eq!(
                PropertyEdit::decode(&bytes).unwrap().edit(),
                Some((hidden, desired))
            );
            assert!(PropertyEdit::decode(&bytes[..31]).is_none());
        }
    }

    #[test]
    fn read_only_or_malformed_values_cannot_become_edits() {
        let read_only = UiProperty {
            local: Some(Hidden),
            available: false,
            ..ORIGINAL
        };
        let reply = encode_property(Ok(read_only));
        assert_eq!(
            decode::<PropertyRow>(&reply).unwrap().property(),
            Some(read_only)
        );
        assert_eq!(
            PropertyEdit::input(read_only, None),
            Err(Error::Unavailable)
        );
        let valid = PropertyEdit::input(ORIGINAL, Some(Hidden)).unwrap();
        for (offset, invalid) in [(28, 0), (28, 4), (29, 4), (29, 2), (30, 2), (31, 4)] {
            let mut bytes = valid;
            bytes[offset] = invalid;
            assert_eq!(PropertyEdit::decode(&bytes).unwrap().edit(), None);
        }
        for range in [0..8, 8..16, 20..28] {
            let mut bytes = valid;
            bytes[range].fill(0);
            assert_eq!(PropertyEdit::decode(&bytes).unwrap().edit(), None);
        }
    }

    #[test]
    fn delayed_stale_and_missing_observations_never_decode_as_a_default() {
        let bytes = encode_property(Ok(ORIGINAL));
        assert_eq!(bytes.len(), 32);
        assert_eq!(
            decode::<PropertyRow>(&bytes).unwrap().property(),
            Some(ORIGINAL)
        );
        for len in 0..bytes.len() {
            assert_eq!(
                decode::<PropertyRow>(&bytes[..len]),
                Err(Error::Unavailable)
            );
        }
        for error in [Error::Busy, Error::Changed, Error::Stale] {
            let mut failure = encode_property(Err(error));
            assert_eq!(decode::<PropertyRow>(&failure), Err(error));
            failure[1] = 1;
            assert_eq!(decode::<PropertyRow>(&failure), Err(Error::Unavailable));
        }
        assert_eq!(decode_fixed::<UiPropertyTicket>(&[0; 9]), None);
        assert_eq!(decode_fixed::<UiPropertyWatch>(&[0; 9]), None);
    }
}
