//! Open Quests on both local controllers. When prompted, have one player
//! open Inspiration and return to Quests. Keep both journals open while
//! the example repeats that change. Close one only after restoration.
use gatekit_sdk::{
    self as sdk, Client,
    inapi::{Error, JournalTab, SplitAction, SplitClient, SplitScreen, SplitStatus, SplitWatch},
};
use std::{
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use JournalTab::{Inspiration, Quests};
static CLIENT: OnceLock<Client> = OnceLock::new();
static WORLD: AtomicU64 = AtomicU64::new(0);
type Result<T> = std::result::Result<T, Error>;

struct Run {
    client: Client,
    api: SplitClient,
    world: u64,
}

fn validate(pair: SplitScreen, world: u64) -> Result<()> {
    let [a, b] = pair.players;
    if pair.revision == 0 || a.actor.world != world || b.actor.world != world {
        return Err(Error::Stale);
    }
    if a.player == 0
        || b.player == 0
        || a.player == b.player
        || a.local == b.local
        || a.actor == b.actor
    {
        return Err(Error::Ambiguous);
    }
    Ok(())
}

// Identify the player by the observed transition, independently of row order.
fn changed(from: SplitScreen, to: SplitScreen, tab: JournalTab) -> Result<u32> {
    let mut player = None;
    for a in from.players {
        let b = to
            .players
            .iter()
            .find(|b| b.player == a.player)
            .ok_or(Error::Stale)?;
        if b.local != a.local || b.actor != a.actor {
            return Err(Error::Stale);
        }
        if b.tab != a.tab && (b.tab != tab || player.replace(a.player).is_some()) {
            return Err(Error::Changed);
        }
    }
    if to.revision == from.revision {
        return Err(Error::Stale);
    }
    player.ok_or(Error::Changed)
}

impl Run {
    fn active(&self) -> bool {
        WORLD.load(Ordering::Acquire) == self.world
    }

    // Only the example's worker waits. Busy means the result is not ready.
    fn collect<T>(&self, mut op: impl FnMut() -> Result<T>) -> Result<T> {
        let deadline = Instant::now() + Duration::from_secs(1800);
        while self.active() && Instant::now() < deadline {
            match op() {
                Err(Error::Busy) => thread::sleep(Duration::from_millis(10)),
                result => return result,
            }
        }
        Err(Error::OutcomeUnknown)
    }

    fn read(&self) -> Result<SplitScreen> {
        let row = self.collect(|| self.api.read());
        self.client.log(&format!("journal read {row:?}"));
        validate(row?, self.world)?;
        row
    }

    fn observation(&self, watch: SplitWatch) -> Result<SplitScreen> {
        loop {
            let event = self.collect(|| self.api.next(watch));
            self.client.log(&format!("journal watch {event:?}"));
            // During a page transition, one journal can briefly be absent.
            let row = match event {
                Err(Error::Unavailable) => continue,
                other => other?,
            };
            validate(row, self.world)?;
            match self.read() {
                Ok(fresh) if fresh == row => return Ok(row),
                Ok(_) | Err(Error::Unavailable) => continue,
                Err(e) => return Err(e),
            }
        }
    }

    fn step(
        &self,
        watch: SplitWatch,
        from: SplitScreen,
        player: u32,
        tab: JournalTab,
    ) -> Result<SplitScreen> {
        if !self.active() {
            return Err(Error::Stale);
        }
        let start = Instant::now();
        let revision = from.revision;
        let ticket = self.api.select(SplitAction {
            revision,
            player,
            tab,
        })?;
        self.client.log(&format!(
            "journal select player={player} tab={tab:?} revision={revision} {ticket:?}"
        ));
        let status = self.collect(|| match self.api.status(ticket)? {
            SplitStatus::Pending => Err(Error::Busy),
            other => Ok(other),
        })?;
        self.client
            .log(&format!("journal {ticket:?} status={status:?}"));
        match status {
            SplitStatus::Dispatched => {}
            SplitStatus::Rejected(e) => return Err(e),
            _ => return Err(Error::OutcomeUnknown),
        }
        let row = self.observation(watch)?;
        if changed(from, row, tab)? != player {
            return Err(Error::Changed);
        }
        // The shared root list is independent of journal ownership. It
        // confirms the page transition but cannot identify the recipient.
        let pages = self.collect(|| self.client.game().ui().surfaces())?;
        let count = |name: &str| {
            pages
                .nodes
                .iter()
                .filter(|node| node.visible == Some(true) && node.name.as_deref() == Some(name))
                .count()
        };
        let roots = (count("JournalQuests_c"), count("JournalInspiration_c"));
        self.client.log(&format!(
            "journal roots revision={} quests={} inspiration={} complete={}",
            pages.revision, roots.0, roots.1, pages.complete
        ));
        if !pages.complete || roots != if tab == Inspiration { (1, 1) } else { (2, 0) } {
            return Err(Error::Changed);
        }
        self.client.log(&format!(
            "journal confirmed player={player} tab={tab:?} elapsed_us={}",
            start.elapsed().as_micros()
        ));
        Ok(row)
    }

    fn exercise(&self, watch: SplitWatch) -> Result<()> {
        let initial = loop {
            let row = self.observation(watch)?;
            if row.players.iter().all(|p| p.tab == Quests) {
                break row;
            }
        };
        self.client.log("Open Inspiration for one player");
        let alternate = self.observation(watch)?;
        let player = changed(initial, alternate, Inspiration)?;
        self.client
            .log(&format!("Return player {player} to Quests"));
        let baseline = self.observation(watch)?;
        if changed(alternate, baseline, Quests)? != player {
            return Err(Error::Changed);
        }

        let denied = self.api.select(SplitAction {
            revision: baseline.revision,
            player: 0,
            tab: Inspiration,
        });
        self.client.log(&format!("journal no player {denied:?}"));
        if !matches!(denied, Err(Error::Ambiguous)) || self.read()? != baseline {
            return Err(Error::Internal);
        }
        let selected = self.step(watch, baseline, player, Inspiration)?;
        // Give the player time to see the confirmed tab before restoring.
        // Only a fresh observation can authorize that second action.
        thread::sleep(Duration::from_secs(2));
        if self.read()? != selected {
            return Err(Error::Stale);
        }
        let restored = self.step(watch, selected, player, Quests)?;
        if self.read()? != restored {
            return Err(Error::Changed);
        }

        self.client
            .log("Journals restored. Close one journal or disconnect a player");
        let closed = self.collect(|| self.api.next(watch));
        self.client.log(&format!("journal closure {closed:?}"));
        // The leaving player's registry entry may already be stale while
        // the UI is still retiring that player's journal.
        if !matches!(closed, Err(Error::Unavailable | Error::Stale))
            || !matches!(self.read(), Err(Error::Unavailable | Error::Stale))
        {
            return Err(Error::Changed);
        }
        let stale = self.api.select(SplitAction {
            revision: restored.revision,
            player,
            tab: Inspiration,
        });
        self.client
            .log(&format!("journal expired selection {stale:?}"));
        if !matches!(stale, Err(Error::Stale)) {
            return Err(Error::Internal);
        }
        Ok(())
    }

    fn run(&self) -> Result<()> {
        self.client.log("Open Quests for both local players");
        let watch = self.collect(|| self.api.watch())?;
        self.client.log(&format!("journal subscribed {watch:?}"));
        let result = self.exercise(watch);
        let stopped = self.collect(|| self.api.stop(watch));
        self.client.log(&format!("journal stop {stopped:?}"));
        result.and(stopped)
    }
}

unsafe extern "C" fn event(raw: *const sdk::Event) {
    // SAFETY: Host lends the event for this callback.
    let (Some(&client), Some(event)) = (CLIENT.get(), unsafe { raw.as_ref() }) else {
        return;
    };
    match event.kind {
        sdk::WORLD_LEAVE | sdk::SHUTDOWN => WORLD.store(0, Ordering::Release),
        sdk::WORLD_ENTER if event.value == 1 && event.generation != 0 => {
            let world = event.generation;
            WORLD.store(world, Ordering::Release);
            if thread::Builder::new()
                .name("Split Journal".into())
                .spawn(move || {
                    let run = Run {
                        client,
                        api: client.game().split_screen(),
                        world,
                    };
                    let result = run.run();
                    if run.active() {
                        client.log(&format!("Split Journal result {result:?}"));
                    }
                })
                .is_err()
            {
                client.log("Split Journal worker unavailable");
            }
        }
        _ => {}
    }
}

/// # Safety
/// Host supplies the process-lifetime API table.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GateKitPluginInit(api: *const sdk::Api) -> i32 {
    let Some(client) = (unsafe { Client::new(api) }) else {
        return 1;
    };
    if CLIENT.set(client).is_err()
        || ![sdk::SHUTDOWN, sdk::WORLD_LEAVE, sdk::WORLD_ENTER]
            .into_iter()
            .all(|kind| client.subscribe(kind, event))
    {
        return 2;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use sdk::inapi::{LocalJournal, Target};

    fn pair() -> SplitScreen {
        SplitScreen {
            revision: 7,
            players: [(13, 0, 10), (42, 1, 20)].map(|(player, local, id)| LocalJournal {
                player,
                local,
                actor: Target {
                    world: 2,
                    uuid: [id; 16],
                    instance: u64::from(id),
                },
                tab: Quests,
            }),
        }
    }

    #[test]
    fn follow_the_changed_player_across_reordered_rows() {
        let before = pair();
        let mut after = before;
        after.revision += 1;
        after.players.swap(0, 1);
        after.players[0].tab = Inspiration;
        assert_eq!(changed(before, after, Inspiration), Ok(42));
        after.players[1].tab = Inspiration;
        assert_eq!(changed(before, after, Inspiration), Err(Error::Changed));
    }

    #[test]
    fn reject_shared_actors_and_reassigned_controls() {
        let before = pair();
        assert_eq!(validate(before, 3), Err(Error::Stale));
        let mut after = before;
        after.players[1].actor = before.players[0].actor;
        assert_eq!(validate(after, 2), Err(Error::Ambiguous));
        after = before;
        after.players[0].local = 1;
        after.players[1].local = 0;
        after.players[1].tab = Inspiration;
        after.revision += 1;
        assert_eq!(changed(before, after, Inspiration), Err(Error::Stale));
    }
}
