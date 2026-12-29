//! One request at the server Story boundary.
use super::*;
use crate::{INAPI_STATUS_CANCEL, INAPI_STATUS_REPLY, INAPI_STATUS_REQUEST};

crate::__gatekit_record! {
    /// A named definition and an optional status instance. Mutations are Cheats.
    StatusRequest {
        /// 0 reads, 1 creates, 2 applies, 3 removes.
        action: u8,
        /// `GK_TEMP_` followed by 1 to 55 uppercase ASCII letters, digits or underscores.
        name: [u8; 128],
        /// Requested Intelligence bonus for creation only.
        intelligence: u8,
        /// Exact active instance to remove. Zero on other operations.
        instance: u64,
    }
}

impl StatusRequest {
    /// Build a checked request. Supply an Intelligence bonus of 1 to 4 only for
    /// creation and an instance ID only for removal. Set unused arguments to zero.
    pub fn new(action: u8, name: &str, intelligence: u8, instance: u64) -> Result<Self, Error> {
        let mut bytes = [0; 128];
        if name.as_bytes().contains(&0) {
            return Err(Error::Invalid);
        }
        bytes
            .get_mut(..name.len())
            .ok_or(Error::Invalid)?
            .copy_from_slice(name.as_bytes());
        let op = Self {
            action,
            name: bytes,
            intelligence,
            instance,
        };
        op.valid().then_some(op).ok_or(Error::Invalid)
    }

    /// Exact identifier, with no truncation, folding or stripping.
    pub fn name(&self) -> Option<&str> {
        let name = reaction::identifier(&self.name)?;
        ((9..=63).contains(&name.len())
            && name.starts_with("GK_TEMP_")
            && name
                .bytes()
                .all(|b| b == b'_' || b.is_ascii_uppercase() || b.is_ascii_digit()))
        .then_some(name)
    }

    /// Check the identifier and arguments required by the action.
    pub fn valid(&self) -> bool {
        self.name().is_some()
            && matches!(
                (self.action, self.intelligence, self.instance),
                (0 | 2, 0, 0) | (1, 1..=4, 0) | (3, 0, 1..)
            )
    }
}

crate::__gatekit_record! {
    /// A single instance on the selected character.
    ActiveStatus {
        name: [u8; 128],
        instance: u64,
        cause: [u8; 16],
    }
}

impl Default for ActiveStatus {
    fn default() -> Self {
        Self {
            name: [0; 128],
            instance: 0,
            cause: [0; 16],
        }
    }
}

impl ActiveStatus {
    /// Return the identifier when the instance has a valid, nonempty name.
    pub fn name(&self) -> Option<&str> {
        reaction::identifier(&self.name).filter(|name| !name.is_empty())
    }
}

/// Server observation associated with one completed request.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StatusReply {
    pub intelligence: i32,
    /// Bonus of the selected definition, or zero if absent.
    pub bonus: u8,
    pub count: u8,
    pub statuses: [ActiveStatus; 32],
}

mod wire {
    crate::__gatekit_record! {
        StatusHeader { intelligence: i32, bonus: u8, count: u8 }
    }
}
use wire::StatusHeader;

impl StatusReply {
    /// All reported instances, or None for an invalid count.
    pub fn active(&self) -> Option<&[ActiveStatus]> {
        self.statuses.get(..usize::from(self.count))
    }

    fn check(&self) -> Result<&[ActiveStatus], Error> {
        let rows = self.active().ok_or(Error::Capacity)?;
        if self.bonus > 4
            || rows.iter().enumerate().any(|(i, row)| {
                row.name().is_none()
                    || row.instance == 0
                    || rows[..i].iter().any(|other| other.instance == row.instance)
            })
        {
            return Err(Error::Unavailable);
        }
        Ok(rows)
    }
}

#[doc(hidden)]
pub const STATUS_REPLY_SIZE: usize =
    1 + ReactionSubscription::SIZE + StatusHeader::SIZE + 32 * ActiveStatus::SIZE;

#[doc(hidden)]
pub fn encode_status_reply(
    id: ReactionSubscription,
    result: Result<StatusReply, Error>,
) -> Vec<u8> {
    let pack = |reply: StatusReply| {
        let rows = reply.check()?;
        let header = StatusHeader {
            intelligence: reply.intelligence,
            bonus: reply.bonus,
            count: reply.count,
        };
        let mut bytes = vec![
            0;
            1 + ReactionSubscription::SIZE
                + StatusHeader::SIZE
                + rows.len() * ActiveStatus::SIZE
        ];
        let (ticket, tail) = bytes[1..].split_at_mut(ReactionSubscription::SIZE);
        let (head, data) = tail.split_at_mut(StatusHeader::SIZE);
        id.encode(ticket).ok_or(Error::Internal)?;
        header.encode(head).ok_or(Error::Internal)?;
        for (row, out) in rows
            .iter()
            .zip(data.as_chunks_mut::<{ ActiveStatus::SIZE }>().0)
        {
            row.encode(out).ok_or(Error::Internal)?;
        }
        Ok(bytes)
    };
    result.and_then(pack).unwrap_or_else(|e| vec![e as u8])
}

fn unpack(id: ReactionSubscription, data: &[u8]) -> Option<StatusReply> {
    let (ticket, data) = data.split_at_checked(ReactionSubscription::SIZE)?;
    if ReactionSubscription::decode(ticket)? != id {
        return None;
    }
    let (head, data) = data.split_at_checked(StatusHeader::SIZE)?;
    let StatusHeader {
        intelligence,
        bonus,
        count,
    } = StatusHeader::decode(head)?;
    if data.len() != usize::from(count) * ActiveStatus::SIZE {
        return None;
    }
    let mut reply = StatusReply {
        intelligence,
        bonus,
        count,
        ..Default::default()
    };
    for (out, row) in reply
        .statuses
        .iter_mut()
        .zip(data.as_chunks::<{ ActiveStatus::SIZE }>().0)
    {
        *out = ActiveStatus::decode(row)?;
    }
    reply.check().ok()?;
    Some(reply)
}

struct Pending {
    client: Client,
    id: ReactionSubscription,
}

impl Drop for Pending {
    fn drop(&mut self) {
        let mut bytes = [0; ReactionSubscription::SIZE];
        if self.id.encode(&mut bytes).is_some() {
            let _ = read::<ReactionSubscription>(self.client, INAPI_STATUS_CANCEL, &bytes);
        }
    }
}

impl Game {
    /// Await a single server request. Start from a native key or research
    /// callback. Dropping the future cannot reverse a dispatched change.
    /// Never replay an uncertain mutation. Check the actual effect separately.
    ///
    /// Only one request can be outstanding. Apply and remove return the
    /// **pre-command** sample. Subscribe with [Game::watch_status_change]
    /// before submission, then match the notification and read again.
    ///
    /// # Errors
    ///
    /// [Error::Invalid] rejects malformed requests and empty target identities.
    /// On world or source loss, an already published result stays with its
    /// original ticket. An unfinished read or a request retired before dispatch
    /// returns [Error::Stale]. A mutation that may have started without a
    /// result returns [Error::OutcomeUnknown]. A lost transport reply yields
    /// [Error::Unavailable] for reads or [Error::OutcomeUnknown] for writes.
    /// Poll or drop woken futures to release their tickets. If all retired
    /// reply slots are occupied, new requests fail with [Error::Capacity].
    pub async fn status_request(
        &self,
        target: Target,
        op: StatusRequest,
    ) -> Result<StatusReply, Error> {
        if !op.valid() || target.world == 0 || target.instance == 0 || target.uuid == [0; 16] {
            return Err(Error::Invalid);
        }
        let mut bytes = [0; Target::SIZE + StatusRequest::SIZE];
        target
            .encode(&mut bytes[..Target::SIZE])
            .ok_or(Error::Invalid)?;
        op.encode(&mut bytes[Target::SIZE..])
            .ok_or(Error::Invalid)?;
        let id: ReactionSubscription = read(self.0, INAPI_STATUS_REQUEST, &bytes)?;
        let _pending = Pending { client: self.0, id };
        if id.world != target.world {
            return Err(Error::Stale);
        }
        let cursor = ReactionCursor {
            world: id.world,
            session: id.session,
            id: id.id,
            position: 0,
        };
        let uncertain = if op.action == 0 {
            Error::Unavailable
        } else {
            Error::OutcomeUnknown
        };
        wait::ready(self.0, INAPI_STATUS_REPLY, cursor)
            .await
            .map_err(|e| {
                if e == Error::Unavailable {
                    uncertain
                } else {
                    e
                }
            })?;
        let mut input = [0; ReactionSubscription::SIZE];
        id.encode(&mut input).ok_or(uncertain)?;
        let mut buffer = vec![0; STATUS_REPLY_SIZE];
        let output =
            request(self.0, INAPI_STATUS_REPLY, &input, &mut buffer).map_err(|_| uncertain)?;
        match output {
            [0, body @ ..] => unpack(id, body).ok_or(uncertain),
            [code] => Err(Error::from_status(*code).unwrap_or(uncertain)),
            _ => Err(uncertain),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    mod delivery;

    const TICKET: ReactionSubscription = ReactionSubscription {
        world: 1,
        session: u64::MAX,
        id: (1 << 53) + 1,
    };

    #[test]
    fn action_specific_inputs_and_exact_name() {
        for (action, bonus, instance) in
            [(0, 0, 0), (1, 1, 0), (1, 4, 0), (2, 0, 0), (3, 0, u64::MAX)]
        {
            let op = StatusRequest::new(action, "GK_TEMP_INT", bonus, instance).unwrap();
            assert_eq!(op.name(), Some("GK_TEMP_INT"));
            let mut data = [0; StatusRequest::SIZE];
            op.encode(&mut data).unwrap();
            assert_eq!(StatusRequest::decode(&data), Some(op));
            data[127] = 1;
            assert!(!StatusRequest::decode(&data).unwrap().valid());
        }
        for (action, bonus, instance) in [
            (0, 0, 1),
            (1, 0, 0),
            (1, 5, 0),
            (1, 3, 5),
            (2, 1, 0),
            (3, 0, 0),
            (4, 0, 0),
        ] {
            assert_eq!(
                StatusRequest::new(action, "GK_TEMP_INT", bonus, instance),
                Err(Error::Invalid)
            );
        }
        for invalid in [
            "",
            "GK_TEMP_",
            "SOME_OTHER_STAT",
            "GK_TEMP_X ",
            "GK_TEMP_A+B",
            "GK_TEMP_low",
            &format!("GK_TEMP_{}", "A".repeat(56)),
            "NAME ",
            "7FIRST",
            "A\0",
            "A\0B",
            "lower",
            "A+B",
            &"A".repeat(64),
        ] {
            assert_eq!(StatusRequest::new(0, invalid, 0, 0), Err(Error::Invalid));
        }
        assert!(StatusRequest::new(0, &format!("GK_TEMP_{}", "A".repeat(55)), 0, 0).is_ok());
    }

    fn full() -> StatusReply {
        let mut reply = StatusReply {
            intelligence: 14,
            bonus: 4,
            count: 32,
            ..Default::default()
        };
        for (i, row) in reply.statuses.iter_mut().enumerate() {
            row.name[..7].copy_from_slice(b"STACKED");
            row.instance = (1 << 53) + i as u64;
            row.cause = [i as u8; 16];
        }
        reply
    }

    #[test]
    fn exact_instances_and_original_ticket_survive_a_full_page() {
        let reply = full();
        let data = encode_status_reply(TICKET, Ok(reply));
        assert_eq!(data.len(), STATUS_REPLY_SIZE);
        let body = &data[1..];
        assert_eq!(unpack(TICKET, body), Some(reply));
        for n in [0, 1, 24, body.len() - 1] {
            assert!(unpack(TICKET, &body[..n]).is_none());
        }
        assert!(
            unpack(
                ReactionSubscription {
                    id: TICKET.id - 1,
                    ..TICKET
                },
                body
            )
            .is_none()
        );
        let mut invalid = body.to_vec();
        invalid[ReactionSubscription::SIZE + StatusHeader::SIZE - 1] = 33;
        invalid.extend_from_slice(&[0; ActiveStatus::SIZE]);
        assert!(unpack(TICKET, &invalid).is_none());
    }

    #[test]
    fn no_truncated_duplicate_or_fabricated_instances() {
        let empty = StatusReply::default();
        assert_eq!(
            unpack(TICKET, &encode_status_reply(TICKET, Ok(empty))[1..]),
            Some(empty)
        );
        let mut reply = full();
        reply.count = 33;
        assert_eq!(
            encode_status_reply(TICKET, Ok(reply)),
            [Error::Capacity as u8]
        );
        reply.count = 32;
        for instance in [0, reply.statuses[31].instance] {
            reply.statuses[0].instance = instance;
            assert_eq!(
                encode_status_reply(TICKET, Ok(reply)),
                [Error::Unavailable as u8]
            );
        }
        assert_eq!(
            encode_status_reply(TICKET, Err(Error::OutcomeUnknown)),
            [Error::OutcomeUnknown as u8]
        );
    }
}
