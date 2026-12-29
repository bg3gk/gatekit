//! A local player's visible reaction controls. Never fill missing controls
//! from the full combat offer, which can change between the two queries.
use super::stream::check_world;
use gatekit_sdk::inapi::{Error, PlayerView, format_uuid};
use serde::Deserialize;
use serde_json::{Value, json};

pub(super) fn description() -> Value {
    let decimal = "canonical decimal u64 string";
    json!({
        "player":"Pass the nonzero player number from inapi.party.controlled.",
        "session":decimal, "question":decimal, "option":decimal,
        "reactor":"Canonical UUID or null when no question is shown.",
        "choice":"Compare world, session and question with choice in inapi.combat.reactions. A zero question means no visible choice. Compare option only when accept is visible. Otherwise option is zero.",
        "controls":"accept and decline report visibility. Check can_accept and can_decline on the full offer before answering."
    })
}

pub(super) fn query(
    world: u64,
    player: &Value,
    read: impl FnOnce(u32) -> Result<PlayerView, Error>,
) -> Result<Value, String> {
    let player = u32::deserialize(player).map_err(|_| Error::Invalid.to_string())?;
    if player == 0 {
        return Err(Error::Invalid.to_string());
    }
    if world == 0 {
        return Err(Error::NoWorld.to_string());
    }
    let view = read(player).map_err(|e| e.to_string())?;
    check_world(world, view.world)?;
    if view.player != player || !view.valid() {
        return Err(Error::Unavailable.to_string());
    }
    Ok(json!({
        "world":view.world, "session":view.session.to_string(), "player":view.player,
        "question":view.question.to_string(), "option":view.option.to_string(),
        "reactor":(view.question != 0).then(|| format_uuid(view.reactor)),
        "accept":view.accept, "decline":view.decline
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const VISIBLE: PlayerView = PlayerView {
        world: 9,
        session: u64::MAX,
        player: 2,
        question: 9_007_199_254_740_993,
        option: 9_007_199_254_740_994,
        reactor: [0x11; 16],
        accept: true,
        decline: true,
    };

    #[test]
    fn inapi_view_only_returns_ids_for_visible_controls() {
        let read = |view| {
            query(9, &json!(2), |player| {
                assert_eq!(player, 2);
                Ok(view)
            })
            .unwrap()
        };
        let mut expected = json!({
            "world":9, "session":"18446744073709551615", "player":2,
            "question":"9007199254740993", "option":"9007199254740994",
            "reactor":"11111111-1111-1111-1111-111111111111",
            "accept":true, "decline":true
        });
        assert_eq!(read(VISIBLE), expected);
        let decline = PlayerView {
            accept: false,
            option: 0,
            ..VISIBLE
        };
        expected["accept"] = json!(false);
        expected["option"] = json!("0");
        assert_eq!(read(decline), expected);
        expected["decline"] = json!(false);
        expected["question"] = json!("0");
        expected["reactor"] = Value::Null;
        assert_eq!(
            read(PlayerView {
                decline: false,
                question: 0,
                reactor: [0; 16],
                ..decline
            }),
            expected
        );
    }

    #[test]
    fn inapi_view_rejects_other_players_worlds_and_inconsistent_replies() {
        let player = json!(2);
        assert_eq!(
            query(0, &player, |_| unreachable!()).unwrap_err(),
            "NoWorld"
        );
        assert_eq!(query(8, &player, |_| Ok(VISIBLE)).unwrap_err(), "Stale");
        assert_eq!(
            query(9, &json!(1), |_| Ok(VISIBLE)).unwrap_err(),
            "Unavailable"
        );
        let hidden = PlayerView {
            accept: false,
            ..VISIBLE
        };
        assert_eq!(
            query(9, &player, |_| Ok(hidden)).unwrap_err(),
            "Unavailable"
        );
        assert_eq!(
            query(9, &player, |_| Err(Error::Ambiguous)).unwrap_err(),
            "Ambiguous"
        );
    }
}
