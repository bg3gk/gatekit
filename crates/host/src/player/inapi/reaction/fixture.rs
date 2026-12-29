//! Replace the engine observation only. Script and peer readers still share
//! the reaction journal, registration, signals and release paths.
use super::*;

pub(in crate::player) static TABLE: Mutex<()> = Mutex::new(());

pub(in crate::player) fn offer() -> ReactionOffer {
    ReactionOffer {
        world: u64::MAX - 1,
        ..tests::question().offer
    }
}

pub(in crate::player) fn publish(state: Result<Option<ReactionOffer>, Error>) -> usize {
    lock(true).unwrap().events.observe(state, same_question)
}

pub(in crate::player) fn begin(owner: &str) -> Result<ReactionSubscription, Error> {
    let offer = offer();
    lock(true)?.events.begin(owner, offer.world, offer.session)
}

pub(in crate::player) fn fail(error: Error) {
    publish(Err(error));
}

// Keep synthetic server observations out of the live book while exercising
// the actual reservation, owner, dispatch and completion checks.
pub(in crate::player) struct Answers(Book);

impl Answers {
    pub(in crate::player) fn reserve(owner: &str) -> (Self, ReactionKey) {
        let mut b = Book::default();
        let offer = offer();
        b.replace(Some(Question {
            offer,
            ..tests::question()
        }));
        let key = b.reserve(offer.world, offer.session, owner).unwrap();
        (Self(b), key)
    }

    pub(in crate::player) fn submit(
        &mut self,
        request: ReactionRequest,
        key: ReactionKey,
        owner: &str,
    ) -> Result<ReactionTicket, Error> {
        self.0.submit(request, key, owner)
    }

    pub(in crate::player) fn watch(
        &mut self,
        ticket: ReactionTicket,
        wake: &Wake,
        owner: &str,
    ) -> Result<notice::Watch<ReactionStatus>, Error> {
        self.0.watch(ticket, wake, owner)
    }

    pub(in crate::player) fn lose_observation(&mut self, sent: bool) {
        let [entry] = self.0.entries.as_mut_slice() else {
            panic!("expected exactly one answer")
        };
        if sent {
            assert!(entry.dispatch());
        }
        entry.fail(Error::Changed);
        assert!(!entry.dispatch());
        self.0.publish();
        assert!(self.0.watchers.is_empty());
    }
}

// Keep the evidence and the ticket in a private book. Completing a
// decline can then precede or follow removal of its question.
pub(in crate::player) fn decline(
    wake: &Wake,
) -> (
    notice::Watch<ReactionStatus>,
    impl FnOnce() -> ReactionStatus + use<>,
) {
    let mut b = Book::default();
    let o = offer();
    b.replace(Some(Question {
        offer: o,
        ..tests::question()
    }));
    let key = b.reserve(o.world, o.session, "").unwrap();
    let request = ReactionRequest {
        world: o.world,
        session: o.session,
        question: o.question,
        option: o.option,
        decision: DECLINE,
    };
    let ticket = b.submit(request, key, "").unwrap();
    assert!(b.entries[0].dispatch());
    let watch = b.subscribe(ticket, Some(wake.clone())).unwrap();
    (watch, move || {
        let entry = &mut b.entries[0];
        entry.sample(true, o.points);
        entry.signal(Event::TurnEnd(o.provoker));
        let result = entry.status;
        assert_eq!(result.state, REACTION_CONFIRMED);
        b.publish();
        assert!(b.watchers.is_empty());
        assert_eq!(b.submit(request, key, ""), Ok(ticket));
        assert!(!b.entries[0].dispatch());
        result
    })
}
