//! Controls presented by the local player's reaction popup.
use super::*;
use crate::{INAPI_VIEW, services::Layout};

/// One observation of a manual Opportunity Attack. Visibility does not
/// establish input authority, readiness, or the contents of rendered pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlayerView {
    /// World generation within this session.
    pub world: u64,
    pub session: u64,
    /// The requested local user ID, as in [ReactionOffer::player].
    pub player: u32,
    /// Zero when neither control is shown.
    pub question: u64,
    /// Zero when the attack option is hidden, even if decline is shown.
    pub option: u64,
    /// Reactor UUID in canonical byte order, all zero when there is no question.
    pub reactor: [u8; 16],
    /// The attack control is shown.
    pub accept: bool,
    /// The decline control is shown.
    pub decline: bool,
}

crate::__gatekit_record! {
    ViewBytes {
        world: u64, session: u64, player: u32, question: u64, option: u64,
        reactor: [u8; 16], accept: u8, decline: u8,
    }
}

impl PlayerView {
    pub const SIZE: usize = ViewBytes::SIZE;

    /// Check the shape of an observation. Only Host can establish freshness.
    pub fn valid(&self) -> bool {
        let shown = self.accept || self.decline;
        self.world != 0
            && self.session != 0
            && self.player != 0
            && (self.question != 0) == shown
            && (self.reactor != [0; 16]) == shown
            && (self.option != 0) == self.accept
    }

    /// Match the identities actually shown. A decline alone identifies
    /// the question but reveals nothing about which option was offered.
    pub fn matches(&self, offer: &ReactionOffer) -> bool {
        self.valid()
            && self.question != 0
            && self.world == offer.world
            && self.session == offer.session
            && self.player == offer.player
            && self.question == offer.question
            && self.reactor == offer.reactor
            && (!self.accept || self.option == offer.option)
    }
}

impl Record for PlayerView {
    const LAYOUT: Layout = Layout {
        name: "PlayerView",
        ..ViewBytes::LAYOUT
    };

    fn decode(bytes: &[u8]) -> Option<Self> {
        let row = ViewBytes::decode(bytes)?;
        if row.accept > 1 || row.decline > 1 {
            return None;
        }
        Some(Self {
            world: row.world,
            session: row.session,
            player: row.player,
            question: row.question,
            option: row.option,
            reactor: row.reactor,
            accept: row.accept == 1,
            decline: row.decline == 1,
        })
    }

    fn encode(&self, bytes: &mut [u8]) -> Option<()> {
        self.valid().then_some(())?;
        ViewBytes {
            world: self.world,
            session: self.session,
            player: self.player,
            question: self.question,
            option: self.option,
            reactor: self.reactor,
            accept: self.accept.into(),
            decline: self.decline.into(),
        }
        .encode(bytes)
    }
}

impl Reply for PlayerView {
    fn valid(&self) -> bool {
        PlayerView::valid(self)
    }
}

fn address(player: u32) -> Result<[u8; 4], Error> {
    (player != 0)
        .then(|| player.to_le_bytes())
        .ok_or(Error::Invalid)
}

fn addressed(player: u32, view: PlayerView) -> Result<PlayerView, Error> {
    (view.player == player)
        .then_some(view)
        .ok_or(Error::Unavailable)
}

query! {
    @emit VIEW, Game::view(&self, player: u32) -> PlayerView {
        addressed(player, read(self.0, INAPI_VIEW, &address(player)?)?)
    }
    "inapi.view", "query", &["player"], PlayerView,
    "Read the manual Opportunity Attack controls shown to one local player.",
    r#"let player = game.party().controlled()?.player;
let view = game.view(player)?;
client.log(&format!("{view:?}"));
for offer in game.combat().reactions()? {
    client.log(&format!("same question={} price={:?}", view.matches(&offer), offer.reaction_cost()));
}"#,
    steam_platform!(),
    "One local player offline in a running world. Pass the user ID from inapi.party.controlled. Enable Ask for Opportunity Attack and equip a main-hand weapon. The first request starts the same observer as inapi.combat.reactions and can return Unavailable before its first publication.",
    concat!(
        "Each request schedules one UI update and reads the latest publication, which may precede the request. The verified keyboard popup supplies accept and decline visibility. Neither flag establishes permission to act or pixel visibility. ",
        "A hidden attack has option zero. When neither control is shown, question is zero and reactor is absent. A server observation with no offer requires subsequent UI confirmation before publication of an empty view. ",
        "Compare world, session, player, question, reactor and any visible option with inapi.combat.reactions. These queries are independent and can observe different updates."
    ),
    "NoWorld means no active world. Unavailable means an unknown player or unverifiable source. Invalid means a zero player ID or malformed input. Ambiguous means no unique choice. Stale means an identity expired. Changed means conflicting samples. Busy means another operation is in progress. Capacity means a limit was reached.",
    "inapi.view [1]",
    guest: PlayerView {
        let bytes = self.0.request(INAPI_VIEW, &address(player)?).await?;
        addressed(player, decode(&bytes)?)
    },
    script: r#"let player = game.party().controlled().await?.player;
let view = game.view(player).await?;
emit(format!("{view:?}"));
for offer in game.combat().reactions().await? {
    emit(format!("same question={} price={:?}", view.matches(&offer), offer.reaction_cost()));
}"#
}

#[cfg(test)]
mod tests {
    use super::*;

    const EMPTY: PlayerView = PlayerView {
        world: u64::MAX,
        session: (1 << 53) + 1,
        player: 0x0012_3456,
        question: 0,
        option: 0,
        reactor: [0; 16],
        accept: false,
        decline: false,
    };

    #[test]
    fn player_view_wire_preserves_exact_ids_and_omits_hidden_fields() {
        let shown = PlayerView {
            question: 1 << 53,
            option: (1 << 53) + 1,
            reactor: [7; 16],
            accept: true,
            decline: true,
            ..EMPTY
        };
        let bytes = encode(Ok(shown));
        assert_eq!(bytes.len(), 55);
        assert_eq!(bytes[1..9], shown.world.to_le_bytes());
        assert_eq!(bytes[9..17], shown.session.to_le_bytes());
        assert_eq!(bytes[17..21], shown.player.to_le_bytes());
        assert_eq!(bytes[21..29], shown.question.to_le_bytes());
        assert_eq!(bytes[29..37], shown.option.to_le_bytes());
        assert_eq!(bytes[37..53], shown.reactor);
        assert_eq!(bytes[53..], [1, 1]);
        for view in [
            EMPTY,
            shown,
            PlayerView {
                decline: false,
                ..shown
            },
            PlayerView {
                accept: false,
                option: 0,
                ..shown
            },
        ] {
            assert_eq!(decode(&encode(Ok(view))), Ok(view));
        }
        for n in 0..bytes.len() {
            assert_eq!(decode::<PlayerView>(&bytes[..n]), Err(Error::Unavailable));
        }
        for range in [1..9, 9..17, 17..21, 21..29, 29..37, 37..53, 53..54] {
            let mut bad = bytes.clone();
            bad[range].fill(0);
            assert_eq!(decode::<PlayerView>(&bad), Err(Error::Unavailable));
        }
        for index in [21, 29, 37, 53, 54] {
            let mut hidden = encode(Ok(EMPTY));
            hidden[index] = 2;
            assert_eq!(decode::<PlayerView>(&hidden), Err(Error::Unavailable));
        }
        let leaked = PlayerView {
            accept: false,
            ..shown
        };
        assert_eq!(
            encode(Ok(leaked)),
            encode::<PlayerView>(Err(Error::Unavailable))
        );
    }

    #[cfg(feature = "guest")]
    #[test]
    fn guest_view_rejects_misaddressed_replies_and_keeps_errors_distinct_from_empty() {
        use std::{
            pin::pin,
            task::{Context, Poll, Waker},
        };
        #[derive(Clone, Copy)]
        struct Wire(Result<PlayerView, Error>);
        impl guest::Transport for Wire {
            async fn request(self, key: u32, input: &[u8]) -> Result<Vec<u8>, Error> {
                assert_eq!(key, INAPI_VIEW);
                assert_eq!(input, [0x56, 0x34, 0x12, 0]);
                Ok(encode(self.0))
            }
        }
        let read = |player, result| {
            let game = guest::Game(Wire(result));
            pin!(game.view(player)).poll(&mut Context::from_waker(Waker::noop()))
        };
        assert_eq!(read(0, Ok(EMPTY)), Poll::Ready(Err(Error::Invalid)));
        let other = PlayerView {
            player: EMPTY.player + 1,
            ..EMPTY
        };
        assert_eq!(
            read(EMPTY.player, Ok(other)),
            Poll::Ready(Err(Error::Unavailable))
        );
        for result in [
            Ok(EMPTY),
            Err(Error::NoWorld),
            Err(Error::Ambiguous),
            Err(Error::Stale),
            Err(Error::Changed),
        ] {
            assert_eq!(read(EMPTY.player, result), Poll::Ready(result));
        }
    }
}
