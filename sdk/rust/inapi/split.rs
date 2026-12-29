//! The two personal controller journals in local co-op.
use super::*;
use crate::{
    INAPI_SPLIT_NEXT, INAPI_SPLIT_READ, INAPI_SPLIT_STATUS, INAPI_SPLIT_STOP, INAPI_SPLIT_SUBMIT,
    INAPI_SPLIT_WATCH,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum JournalTab {
    Quests = 1,
    Inspiration = 2,
}

impl JournalTab {
    fn parse(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Quests),
            2 => Some(Self::Inspiration),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LocalJournal {
    /// Party user. Supply this value to SplitAction.
    pub player: u32,
    /// Local UI owner. Neither the controller slot nor the screen position.
    pub local: u16,
    pub actor: Target,
    pub tab: JournalTab,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SplitScreen {
    /// Expires when either binding or selection changes.
    pub revision: u64,
    pub players: [LocalJournal; 2],
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SplitAction {
    pub revision: u64,
    /// A zero user leaves the destination ambiguous.
    pub player: u32,
    pub tab: JournalTab,
}

crate::__gatekit_record! { #[must_use] SplitWatch {id:u64} }
crate::__gatekit_record! { #[must_use] SplitTicket {id:u64} }
impl Reply for SplitWatch {
    fn valid(&self) -> bool {
        self.id != 0
    }
}
impl Reply for SplitTicket {
    fn valid(&self) -> bool {
        self.id != 0
    }
}

/// A dispatch receipt. Verify the result against both journals.
pub type SplitStatus = CreationStatus;

crate::__gatekit_record! { Command {revision:u64,player:u32,tab:u8} }
impl SplitAction {
    #[doc(hidden)]
    pub const SIZE: usize = Command::SIZE;
    #[doc(hidden)]
    pub fn decode(data: &[u8]) -> Option<Self> {
        let c = Command::decode(data)?;
        Some(Self {
            revision: c.revision,
            player: c.player,
            tab: JournalTab::parse(c.tab)?,
        })
    }
}

const ROW: usize = 4 + 2 + Target::SIZE + 1;
impl SplitScreen {
    #[doc(hidden)]
    pub const SIZE: usize = 8 + 2 * ROW;
    #[doc(hidden)]
    pub fn valid(&self) -> bool {
        let [a, b] = self.players;
        self.revision != 0
            && a.actor.world == b.actor.world
            && a.local != b.local
            && a.player != b.player
            && a.actor.instance != b.actor.instance
            && a.actor.uuid != b.actor.uuid
            && self.players.iter().all(|p| {
                p.player != 0
                    && p.player != u32::MAX
                    && p.local != u16::MAX
                    && p.actor.world != 0
                    && p.actor.instance != 0
                    && p.actor.uuid != [0; 16]
            })
    }
    fn decode(data: &[u8]) -> Option<Self> {
        if data.len() != Self::SIZE {
            return None;
        }
        let row = |p: &[u8]| {
            Some(LocalJournal {
                player: u32::from_le_bytes(p[..4].try_into().ok()?),
                local: u16::from_le_bytes(p[4..6].try_into().ok()?),
                actor: Target::decode(&p[6..ROW - 1])?,
                tab: JournalTab::parse(p[ROW - 1])?,
            })
        };
        let value = Self {
            revision: u64::from_le_bytes(data[..8].try_into().ok()?),
            players: [row(&data[8..8 + ROW])?, row(&data[8 + ROW..])?],
        };
        value.valid().then_some(value)
    }
}

#[doc(hidden)]
pub fn encode_split(result: Result<Option<SplitScreen>, Error>) -> Vec<u8> {
    let state = match result {
        Ok(Some(v)) if v.valid() => v,
        Ok(_) => return vec![Error::Unavailable as u8],
        Err(e) => return vec![e as u8],
    };
    let mut out = vec![0; 1 + SplitScreen::SIZE];
    out[1..9].copy_from_slice(&state.revision.to_le_bytes());
    for (p, b) in state
        .players
        .into_iter()
        .zip(out[9..].as_chunks_mut::<ROW>().0)
    {
        b[..4].copy_from_slice(&p.player.to_le_bytes());
        b[4..6].copy_from_slice(&p.local.to_le_bytes());
        p.actor.encode(&mut b[6..ROW - 1]).unwrap();
        b[ROW - 1] = p.tab as u8;
    }
    out
}

#[derive(Clone, Copy)]
pub struct SplitClient(Client);
impl Game {
    /// Access both players' journals in a running local split-screen game.
    pub fn split_screen(&self) -> SplitClient {
        SplitClient(self.0)
    }
}
impl SplitClient {
    fn sample(&self, key: u32, input: &[u8]) -> Result<SplitScreen, Error> {
        let mut bytes = [0; 1 + SplitScreen::SIZE];
        let data = payload(request(self.0, key, input, &mut bytes)?)?;
        SplitScreen::decode(data).ok_or(Error::Unavailable)
    }
    /// Collect a separate observation. Retry Busy on a later callback.
    pub fn read(&self) -> Result<SplitScreen, Error> {
        self.sample(INAPI_SPLIT_READ, &[])
    }
    /// Subscribe to initial state and changes to either journal.
    pub fn watch(&self) -> Result<SplitWatch, Error> {
        read(self.0, INAPI_SPLIT_WATCH, &[])
    }
    /// Busy means no delivery yet. Recreate the reader after a gap (Changed).
    pub fn next(&self, watch: SplitWatch) -> Result<SplitScreen, Error> {
        if !watch.valid() {
            return Err(Error::Invalid);
        }
        self.sample(INAPI_SPLIT_NEXT, &watch.id.to_le_bytes())
    }
    /// Release the reader for both journals and discard pending observations.
    pub fn stop(&self, watch: SplitWatch) -> Result<(), Error> {
        if !watch.valid() {
            return Err(Error::Invalid);
        }
        let echo: SplitWatch = read(self.0, INAPI_SPLIT_STOP, &watch.id.to_le_bytes())?;
        (echo == watch).then_some(()).ok_or(Error::Stale)
    }
    /// Use the last revision delivered to this package. Never replay an uncertain request.
    pub fn select(&self, action: SplitAction) -> Result<SplitTicket, Error> {
        let mut input = [0; Command::SIZE];
        Command {
            revision: action.revision,
            player: action.player,
            tab: action.tab as u8,
        }
        .encode(&mut input)
        .ok_or(Error::Invalid)?;
        let mut bytes = [0; 1 + SplitTicket::SIZE];
        let reply = request(self.0, INAPI_SPLIT_SUBMIT, &input, &mut bytes)
            .map_err(|_| Error::OutcomeUnknown)?;
        decode_fixed(reply).ok_or(Error::OutcomeUnknown)?
    }
    /// Check dispatch of one selection. Verify its effect on both players' journals separately.
    pub fn status(&self, ticket: SplitTicket) -> Result<SplitStatus, Error> {
        if !ticket.valid() {
            return Err(Error::Invalid);
        }
        let mut bytes = [0; 3];
        creation::decode_status(request(
            self.0,
            INAPI_SPLIT_STATUS,
            &ticket.id.to_le_bytes(),
            &mut bytes,
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> SplitScreen {
        SplitScreen {
            revision: 7,
            players: [1u8, 2].map(|id| LocalJournal {
                player: 90 - u32::from(id),
                local: u16::from(id),
                tab: if id == 1 {
                    JournalTab::Inspiration
                } else {
                    JournalTab::Quests
                },
                actor: Target {
                    world: 4,
                    uuid: [id; 16],
                    instance: 300 + u64::from(id),
                },
            }),
        }
    }

    #[test]
    fn preserve_both_identities_and_reject_partial_or_unknown_data() {
        let expected = state();
        let mut bytes = encode_split(Ok(Some(expected)));
        assert_eq!(
            SplitScreen::decode(payload(&bytes).unwrap()),
            Some(expected)
        );
        for length in 0..SplitScreen::SIZE {
            assert_eq!(SplitScreen::decode(&bytes[1..1 + length]), None);
        }
        bytes[8 + ROW] = 0xff;
        assert_eq!(SplitScreen::decode(&bytes[1..]), None);
        let mut action = [0; SplitAction::SIZE];
        action[12] = 3;
        assert_eq!(SplitAction::decode(&action), None);
    }

    #[test]
    fn reject_duplicate_or_cross_world_journals() {
        let reject = |edit: fn(&mut LocalJournal, LocalJournal)| {
            let mut row = state();
            let first = row.players[0];
            edit(&mut row.players[1], first);
            assert_eq!(encode_split(Ok(Some(row))), [Error::Unavailable as u8]);
        };
        reject(|p, a| p.local = a.local);
        reject(|p, a| p.player = a.player);
        reject(|p, a| p.actor.uuid = a.actor.uuid);
        reject(|p, a| p.actor.instance = a.actor.instance);
        reject(|p, _| p.actor.world += 1);
    }
}
