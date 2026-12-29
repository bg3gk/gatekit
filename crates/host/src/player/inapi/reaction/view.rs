//! Presentation is sampled by the UI owner, never by the caller. Only
//! copied identities and effective visibility survive the callback.
use super::*;

pub(super) fn needs_ui(b: &Book) -> bool {
    if let Some(e) = b.entries.last().filter(|e| e.active()) {
        return b.current.is_some() && e.status.state == REACTION_QUEUED && e.checked;
    }
    if b.current.is_some() {
        return !b.view_only || b.view_pending;
    }
    b.empty.is_some() && b.view_pending
}

pub(super) fn full(b: &mut Book) {
    if b.view_only {
        b.view_only = false;
        UI.store(needs_ui(b), Release);
    }
}

pub(super) fn controls(
    visible: [bool; 2],
    bound: [bool; 2],
    identified: bool,
) -> Result<[bool; 2], Error> {
    if visible
        .into_iter()
        .zip(bound)
        .any(|(shown, valid)| shown && (!valid || !identified))
    {
        return Err(Error::Unavailable);
    }
    Ok(visible)
}

fn absence(pred: usize, world: u64) -> Result<(Target, u32), Error> {
    // SAFETY: called from the same locked predicate callback as popup::inspect.
    let ui = unsafe { container_ui::Ui::from_pred(pred)? };
    let hero = controlled()?;
    unchanged(world, hero.world)?;
    ui.owner(hero.target(), hero.player)?;
    // The server can remove its question before the client closes the page.
    if ui.page("ReactionDecisionPopup")?.is_some() {
        return Err(Error::Busy);
    }
    Ok((hero.target(), hero.player))
}

pub(super) fn empty(pred: usize, key: (u64, u64), serial: u64) {
    let result = absence(pred, key.0);
    let Ok(mut b) = book() else { return };
    if b.empty == Some(key) && b.serial == serial && b.current.is_none() {
        b.absent = Some(result);
        b.view_pending = false;
        update(&mut b);
    }
}

pub(crate) fn view(player: u32) -> Result<PlayerView, Error> {
    presented(player, true)
}

pub(in crate::player::inapi) fn presented(player: u32, worker: bool) -> Result<PlayerView, Error> {
    if player == 0 {
        return Err(Error::Invalid);
    }
    let hero = controlled()?;
    if player != hero.player {
        return Err(Error::Unavailable);
    }
    let mut b = lock(worker)?;
    if !b.probe && !b.events.active() && !b.entries.last().is_some_and(|e| e.active()) {
        b.view_only = true;
    }
    b.view_pending = true;
    UI.store(needs_ui(&b), Release);
    let offer = immediate(&mut b, hero.world)?;
    let result = project(&b, hero.target(), player, session()?, offer);
    drop(b);
    let after = controlled()?;
    unchanged((hero.target(), player), (after.target(), after.player))?;
    result
}

fn project(
    b: &Book,
    hero: Target,
    player: u32,
    session: u64,
    offer: Option<ReactionOffer>,
) -> Result<PlayerView, Error> {
    let mut row = PlayerView {
        world: hero.world,
        session,
        player,
        question: 0,
        option: 0,
        reactor: [0; 16],
        accept: false,
        decline: false,
    };
    if b.entries.last().is_some_and(|e| e.active()) {
        return Err(Error::Busy);
    }
    if let Some(o) = offer {
        let q = b.current.ok_or(Error::Stale)?;
        unchanged(q.offer, o)?;
        unchanged(
            (hero.world, session, player, hero.uuid, hero.instance),
            (o.world, o.session, o.player, o.reactor, q.controlled),
        )?;
        let [accept, decline] = b.shown.ok_or(Error::Unavailable)??;
        if accept || decline {
            row.question = o.question;
            row.reactor = o.reactor;
            row.accept = accept;
            row.decline = decline;
            if accept {
                row.option = o.option;
            }
        }
    } else {
        unchanged((hero, player), b.absent.ok_or(Error::Unavailable)??)?;
    }
    Ok(row)
}

#[cfg(test)]
mod tests {
    use super::super::tests::question;
    use super::*;
    fn target(q: Question) -> Target {
        Target {
            world: q.offer.world,
            uuid: q.offer.reactor,
            instance: q.controlled,
        }
    }
    #[test]
    fn a_view_request_does_not_leave_a_popup_walk_running() {
        let mut b = Book::default();
        let q = question();
        b.view_only = true;
        b.view_pending = true;
        b.empty = Some((q.offer.world, q.generation));
        assert!(needs_ui(&b));
        b.view_pending = false;
        assert!(!needs_ui(&b));
        b.empty = None;
        b.replace(Some(q));
        assert!(!needs_ui(&b));
        b.view_pending = true;
        assert!(needs_ui(&b));
        b.view_pending = false;
        assert!(!needs_ui(&b));
        b.view_only = false;
        assert!(needs_ui(&b));
    }

    #[test]
    fn hidden_choices_do_not_disclose_the_server_row() {
        let mut b = Book::default();
        let mut q = question();
        q.offer.available = 0;
        q.offer.accept_reason = ANSWER_UNAVAILABLE;
        b.replace(Some(q));
        let read = |book: &Book| project(book, target(q), 1, q.offer.session, Some(q.offer));
        assert_eq!(read(&b), Err(Error::Unavailable));
        b.shown = Some(controls([true, true], [true, true], true));
        assert!(read(&b).unwrap().accept);
        b.shown = Some(controls([false, true], [false, true], true));
        let row = read(&b).unwrap();
        assert!(row.decline && !row.accept && row.matches(&q.offer));
        assert_eq!(row.option, 0);
        b.shown = Some(controls([false, false], [false, false], false));
        let row = read(&b).unwrap();
        assert_eq!((row.question, row.option, row.reactor), (0, 0, [0; 16]));
        assert!(row.valid());
        for untrusted in [
            controls([true, true], [true, true], false),
            controls([true, true], [false, true], true),
        ] {
            b.shown = Some(untrusted);
            assert_eq!(read(&b), Err(Error::Unavailable));
        }
    }
    #[test]
    fn replacing_the_question_or_control_breaks_the_join() {
        let mut b = Book::default();
        let q = question();
        b.replace(Some(q));
        b.shown = Some(Ok([true, true]));
        let actor = target(q);
        for (hero, player, session) in [
            (actor, 2, q.offer.session),
            (actor, 1, q.offer.session + 1),
            (Target { world: 2, ..actor }, 1, q.offer.session),
            (
                Target {
                    instance: actor.instance + 1,
                    ..actor
                },
                1,
                q.offer.session,
            ),
            (
                Target {
                    uuid: [1; 16],
                    ..actor
                },
                1,
                q.offer.session,
            ),
        ] {
            assert_eq!(
                project(&b, hero, player, session, Some(q.offer)),
                Err(Error::Stale)
            );
        }
        assert_eq!(
            snapshot(&b, actor.world, q.generation + 1),
            Err(Error::Stale)
        );
        b.replace(Some(Question {
            shared: q.shared + 1,
            ..q
        }));
        assert_eq!(b.shown, None);
        assert_eq!(
            project(&b, actor, 1, q.offer.session, Some(q.offer)),
            Err(Error::Stale)
        );
        b.retire(actor.world);
        assert!(b.current.is_none() && b.shown.is_none());
    }
    #[test]
    fn an_empty_server_needs_a_matching_ui_observation() {
        let q = question();
        let mut b = Book::default();
        b.empty = Some((q.offer.world, q.generation));
        let read = |b: &Book| project(b, target(q), 1, q.offer.session, None);
        assert_eq!(read(&b), Err(Error::Unavailable));
        for error in [Error::Busy, Error::Ambiguous, Error::NoWorld] {
            b.absent = Some(Err(error));
            assert_eq!(read(&b), Err(error));
        }
        b.absent = Some(Ok((target(q), 2)));
        assert_eq!(read(&b), Err(Error::Stale));
        b.absent = Some(Ok((target(q), 1)));
        assert!(read(&b).unwrap().valid());
        b.retire(q.offer.world);
        assert_eq!(read(&b), Err(Error::Unavailable));
    }
}
