//! One owner per task generation and scope. The worker never blocks
//! for a UI callback, including when the first observation is pending.
use super::*;
use crate::player::{input_query, input_read, input_register, input_retire};

#[derive(Default)]
pub(super) struct Client {
    owner: Option<String>,
}

impl Client {
    fn acquire(&mut self, task: &str, world: u64) -> Result<&str, Error> {
        if self.owner.is_none() {
            let owner = format!("{task}:{world}");
            input_register(&owner)?;
            self.owner = Some(owner);
        }
        self.owner.as_deref().ok_or(Error::Unavailable)
    }

    pub(super) fn release(&mut self) {
        if let Some(owner) = self.owner.take() {
            input_retire(&owner);
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.release();
    }
}

fn failure(key: u32, output: usize, error: Error) -> Vec<u8> {
    // Status uses a variable-length envelope. All other replies are fixed.
    if matches!(
        key,
        sdk::INAPI_KEYBOARD_STATUS
            | sdk::INAPI_MOUSE_STATUS
            | sdk::INAPI_PAD_STATUS
            | sdk::INAPI_INPUT_STATUS
    ) {
        return vec![error as u8];
    }
    let mut data = vec![0; output];
    data[0] = error as u8;
    data
}

impl Game {
    pub(super) fn input_sample(&mut self, key: u32, data: &[u8]) {
        if matches!(
            key,
            sdk::INAPI_KEYBOARD_NEXT
                | sdk::INAPI_MOUSE_NEXT
                | sdk::INAPI_PAD_NEXT
                | sdk::INAPI_FOCUS_NEXT
        ) && data.first() == Some(&0)
        {
            self.cost.updates += 1;
        }
    }

    fn wait_input(
        &mut self,
        key: u32,
        output: usize,
        mut watch: inapi::notice::Watch<Vec<u8>>,
    ) -> Option<Vec<u8>> {
        let failed = move |error| failure(key, output, error);
        self.cost.waits += 1;
        if let Some(result) = watch.take() {
            let data = result.unwrap_or_else(failed);
            self.input_sample(key, &data);
            return Some(data);
        }
        self.action = Some(actions::Pending(Box::new(move || {
            let (published, result) = watch.take_timed()?;
            Some((published, reply(key, result.unwrap_or_else(failed))))
        })));
        self.event = "AwaitInput".into();
        None
    }

    pub(super) fn input_request(
        &mut self,
        key: u32,
        bytes: &[u8],
        wake: &Wake,
    ) -> Result<Option<Vec<u8>>, String> {
        let query = inapi::Query::for_request(key, bytes.len())
            .filter(|q| q.input == bytes.len())
            .ok_or("Invalid input operation or payload")?;
        let failed = move |error| failure(key, query.output, error);
        let owner = match self.input.acquire(&self.reader_owner, self.world) {
            Ok(owner) => owner,
            Err(error) => return Ok(Some(failed(error))),
        };
        let start = Instant::now();
        if matches!(
            key,
            sdk::INAPI_KEYBOARD_READ
                | sdk::INAPI_KEYBOARD_NEXT
                | sdk::INAPI_MOUSE_READ
                | sdk::INAPI_MOUSE_NEXT
                | sdk::INAPI_PAD_READ
                | sdk::INAPI_PAD_NEXT
                | sdk::INAPI_FOCUS_READ
                | sdk::INAPI_FOCUS_NEXT
        ) {
            let result = input_read(owner, key, bytes, Some(wake.clone()));
            self.cost.reads += 1;
            self.cost.read_ns += start.elapsed().as_nanos() as u64;
            let watch = match result {
                Ok(watch) => watch,
                Err(error) => return Ok(Some(failed(error))),
            };
            return Ok(self.wait_input(key, query.output, watch));
        }
        let data = input_query(owner, key, bytes).unwrap_or_else(failed);
        let ns = start.elapsed().as_nanos() as u64;
        match key {
            sdk::INAPI_KEYBOARD_SUBMIT
            | sdk::INAPI_KEYBOARD_TEXT
            | sdk::INAPI_MOUSE_SUBMIT
            | sdk::INAPI_PAD_SUBMIT
            | sdk::INAPI_INPUT_SUBMIT => {
                self.cost.submissions += 1;
                self.cost.submit_ns += ns;
            }
            sdk::INAPI_KEYBOARD_WATCH
            | sdk::INAPI_MOUSE_WATCH
            | sdk::INAPI_PAD_WATCH
            | sdk::INAPI_FOCUS_WATCH => {
                self.cost.registrations += 1;
                self.cost.register_ns += ns;
            }
            _ => {
                self.cost.reads += 1;
                self.cost.read_ns += ns;
            }
        }
        Ok(Some(data))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sdk::inapi::KeyboardState;
    use sdk::{INAPI_KEYBOARD_NEXT as NEXT, INAPI_KEYBOARD_WATCH as WATCH};

    #[test]
    fn input_wait_distinguishes_buffered_delayed_and_retired_updates() {
        let wake = Wake::new().unwrap();
        let mut game = Game::console(12, 1, 0);
        let size = 1 + KeyboardState::SIZE;
        let busy = encode::<KeyboardState>(Err(Error::Busy));
        let (publish, watch) = inapi::notice::fixture(&wake);
        assert!(publish(Err(Error::Busy)));
        assert_eq!(game.wait_input(NEXT, size, watch), Some(busy.clone()));
        assert!(!game.watching());
        let (publish, watch) = inapi::notice::fixture(&wake);
        assert_eq!(game.wait_input(NEXT, size, watch), None);
        assert!(game.watching());
        assert_eq!(game.notification(), None);
        assert!(publish(Err(Error::Busy)));
        assert_eq!(game.notification(), Some(reply(NEXT, busy)));
        assert_eq!(game.event, "InputResult");
        assert_eq!(game.notification(), None);
        assert_eq!(game.cost.updates, 0);
        let sample = encode(Ok(inapi::ui::keyboard::Press::fixture(
            &[sdk::inapi::Key::Escape],
            false,
        )
        .state));
        let (publish, watch) = inapi::notice::fixture(&wake);
        assert!(publish(Ok(sample.clone())));
        assert_eq!(game.wait_input(NEXT, size, watch), Some(sample.clone()));
        assert_eq!(game.cost.updates, 1);
        let (publish, watch) = inapi::notice::fixture(&wake);
        assert_eq!(game.wait_input(NEXT, size, watch), None);
        assert!(publish(Ok(sample.clone())));
        assert_eq!(game.notification(), Some(reply(NEXT, sample)));
        assert_eq!(game.cost.updates, 2);
        let (publish, watch) = inapi::notice::fixture(&wake);
        assert_eq!(game.wait_input(NEXT, size, watch), None);
        game.left();
        assert!(!publish(Err(Error::Changed)));
        assert!(!game.watching());
        assert_eq!(game.notification(), None);
        assert_eq!(game.cost.updates, 2);
    }

    #[test]
    fn input_authority_is_local_to_task_generation_and_world() {
        let mut task = Game::console(121, 1, 0);
        let mut replacement = Game::console(121, 2, 0);
        let acquire = |game: &mut Game| {
            game.input
                .acquire(&game.reader_owner, game.world)
                .map(str::to_owned)
                .unwrap()
        };
        let old = acquire(&mut task);
        let new = acquire(&mut replacement);
        let released = |name: &str| {
            input_register(name).unwrap();
            input_retire(name);
        };
        assert_ne!(old, new);
        assert_eq!(input_register(&old), Err(Error::Busy));
        task.clear();
        assert_eq!(acquire(&mut task), old);
        task.left();
        released(&old);
        assert_eq!(input_register(&new), Err(Error::Busy));
        task.world = 1;
        let entered = acquire(&mut task);
        assert_ne!(old, entered);
        drop(task);
        released(&entered);
        drop(replacement);
        released(&new);
    }

    #[test]
    fn input_scope_and_payload_are_checked_before_admission() {
        let wake = Wake::new().unwrap();
        let world = AtomicU64::new(1);
        let mut task = Game::console(122, 1, 0);
        task.renew();
        let stale = task.request(WATCH, &[], None, &world, &wake).unwrap();
        assert!(matches!(stale, Some(Resume::Event(row)) if row["event"] == "WorldLeft"));
        task.world = 1;
        assert!(task.request(WATCH, &[0], None, &world, &wake).is_err());
        assert!(task.input.owner.is_none());
    }

    #[test]
    fn installed_tasks_share_neither_scope_nor_input_authority() {
        let wake = Wake::new().unwrap();
        let world = AtomicU64::new(1);
        let mut session = Game::package("example", 1, 0);
        let mut entered = Game::package("example", 1, 1);
        session.renew();
        entered.renew();
        for key in [sdk::INAPI_PARTY_CONTROLLED, sdk::INAPI_UI_ACTIVATE] {
            assert!(session.session_request(key, &[], &wake).is_err());
        }
        assert!(session.input.owner.is_none());
        // No game is running. Check registration independently of source
        // availability or contention with another fixture on this worker.
        session.session_request(WATCH, &[], &wake).unwrap();
        entered.request(WATCH, &[], None, &world, &wake).unwrap();
        let a = session.input.owner.clone().unwrap();
        let b = entered.input.owner.clone().unwrap();
        assert_ne!(a, b);
        assert_eq!(input_register(&a), Err(Error::Busy));
        drop(entered);
        input_register(&b).unwrap();
        input_retire(&b);
        assert_eq!(input_register(&a), Err(Error::Busy));
        drop(session);
        input_register(&a).unwrap();
        input_retire(&a);
    }
}
