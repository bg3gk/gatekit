use super::OUTPUT;
#[cfg(any(test, target_arch = "wasm32"))]
use super::{Turn, Wait};
use crate::inapi::{
    Error,
    guest::{Game, Input, Transport, Ui},
};
use std::{
    cell::RefCell,
    fmt::{self, Display, Write},
    future::poll_fn,
    task::Poll,
};
#[cfg(any(test, target_arch = "wasm32"))]
use std::{
    pin::Pin,
    task::{Context, Waker},
};

/// The `game` passed to a [world task](crate::world_task). Its requests
/// are sequential. Suspend only on SDK operations in this task.
pub type WorldGame = Game<Package>;

/// The `game` passed to a [session task](crate::session_task). Await one
/// SDK operation at a time. For character access use [WorldGame].
#[derive(Clone, Copy)]
pub struct SessionGame(WorldGame);

impl SessionGame {
    /// Access this task's input before world entry and in a running world.
    pub fn input(self) -> Input<Package> {
        self.0.input()
    }

    /// Inspect the UI and operate focused fields. UI activation, reservation
    /// and activation ticket methods require a [world task](crate::world_task).
    pub fn ui(self) -> Ui<Package> {
        self.0.ui()
    }
}

#[derive(Clone, Copy)]
pub struct Package;

#[derive(Default)]
struct Exchange {
    reply: Option<Vec<u8>>,
    request: Option<(u32, Vec<u8>)>,
    output: String,
    overflow: bool,
}

#[cfg(any(test, target_arch = "wasm32"))]
type Task = Pin<Box<dyn Future<Output = Result<(), String>>>>;

thread_local! {
    static EXCHANGE: RefCell<Exchange> = RefCell::default();
    #[cfg(any(test, target_arch = "wasm32"))]
    static WAITING: RefCell<Option<(u32, Task)>> = const { RefCell::new(None) };
}

impl Transport for Package {
    async fn request(self, key: u32, input: &[u8]) -> Result<Vec<u8>, Error> {
        let mut request = Some((key, input.to_vec()));
        poll_fn(move |_| {
            EXCHANGE.with_borrow_mut(|exchange| {
                if let Some(request) = request.take() {
                    assert!(
                        exchange.request.replace(request).is_none(),
                        "Concurrent waits"
                    );
                    return Poll::Pending;
                }
                Poll::Ready(exchange.reply.take().ok_or(Error::Unavailable))
            })
        })
        .await
    }
}

impl Write for Exchange {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if s.len() > OUTPUT - self.output.len() {
            return Err(fmt::Error);
        }
        self.output.push_str(s);
        Ok(())
    }
}

/// Append a line to the installed task's log. Each poll allows up to 2048
/// UTF-8 bytes including line separators. Overflow ends the task.
/// An error shares this space with the most recent lines of output.
pub fn emit(value: impl Display) {
    EXCHANGE.with_borrow_mut(|exchange| {
        let separator = if exchange.output.is_empty() { "" } else { "\n" };
        if write!(exchange, "{separator}{value}").is_err() {
            exchange.overflow = true;
        }
    });
}

#[cfg(any(test, target_arch = "wasm32"))]
fn drive<F>(input: &[u8], start: impl FnOnce(WorldGame) -> F) -> Option<Turn>
where
    F: Future<Output = Result<(), String>> + 'static,
{
    let mut task = match (WAITING.take(), input) {
        (None, []) => Box::pin(start(Game(Package))) as Task,
        (Some((expected, task)), [0, bytes @ ..]) => {
            let (key, reply) = bytes.split_first_chunk::<4>()?;
            if u32::from_le_bytes(*key) != expected {
                return None;
            }
            EXCHANGE.with_borrow_mut(|exchange| exchange.reply = Some(reply.to_vec()));
            task
        }
        _ => return None,
    };
    let result = task.as_mut().poll(&mut Context::from_waker(Waker::noop()));
    let Exchange {
        request,
        reply,
        output,
        overflow,
    } = EXCHANGE.take();
    let fail = |error: String| {
        // Preserve evidence emitted immediately before an error, including
        // the last observed status of an action that may have taken effect.
        let remaining = OUTPUT.saturating_sub(error.len() + 1);
        let from = output.ceil_char_boundary(output.len().saturating_sub(remaining));
        let output = match (&output[from..], error.is_empty()) {
            ("", _) => error,
            (_, true) => output.clone(),
            (tail, false) => format!("{tail}\n{error}"),
        };
        Some(Turn {
            wait: Wait::Error,
            output,
        })
    };
    if overflow {
        return fail("Task output exceeds 2048 bytes".into());
    }
    let wait = match (result, request, reply) {
        (Poll::Pending, Some((key, input)), None) => {
            WAITING.set(Some((key, task)));
            Wait::Inapi(key, input)
        }
        (Poll::Ready(Ok(())), None, None) => Wait::Done,
        (Poll::Ready(Err(error)), None, None) if error.len() <= OUTPUT => return fail(error),
        (Poll::Ready(Err(_)), None, None) => return fail("Task error exceeds 2048 bytes".into()),
        _ => return fail("Expected one sequential InAPI wait".into()),
    };
    Some(Turn { wait, output })
}

#[cfg(target_arch = "wasm32")]
pub fn poll_session<F>(length: i32, start: impl FnOnce(SessionGame) -> F) -> i32
where
    F: Future<Output = Result<(), String>> + 'static,
{
    poll(length, |game| start(SessionGame(game)))
}

#[cfg(target_arch = "wasm32")]
pub fn poll<F>(length: i32, start: impl FnOnce(WorldGame) -> F) -> i32
where
    F: Future<Output = Result<(), String>> + 'static,
{
    crate::services::wasm::enter(|bytes| {
        let input = bytes.get(..usize::try_from(length).ok()?)?;
        drive(input, start)?.encode(bytes)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_preserves_status_and_fits_whole_characters() {
        let failed = |status: String, error: String| {
            let turn = drive(&[], |_| async move {
                emit(status);
                Err(error)
            })
            .unwrap();
            assert_eq!(turn.wait, Wait::Error);
            assert!(turn.output.len() <= OUTPUT);
            turn.output
        };
        assert_eq!(
            failed("OutcomeUnknown".into(), "Open was not confirmed".into()),
            "OutcomeUnknown\nOpen was not confirmed"
        );
        assert_eq!(
            failed("λ".repeat(OUTPUT / 2), "No".into()),
            format!("{}\nNo", "λ".repeat(OUTPUT / 2 - 2))
        );
        assert_eq!(failed("ok".into(), "x".repeat(OUTPUT)), "x".repeat(OUTPUT));
    }

    #[test]
    fn wrong_key_drops_the_waiter_and_a_late_reply_cannot_restart_it() {
        let start = |game: WorldGame| async move {
            let _hero = game.party().controlled().await?;
            panic!("wrong reply delivered")
        };
        let request = drive(&[], start).unwrap();
        let Wait::Inapi(key, _) = request.wait else {
            panic!()
        };
        let reply = |key: u32| [&[0_u8][..], &key.to_le_bytes()].concat();
        assert!(drive(&reply(!key), start).is_none());
        assert!(drive(&reply(key), start).is_none());
    }

    #[test]
    fn reject_unscheduled_wait_and_oversized_output() {
        let turn = drive(&[], |_| std::future::pending()).unwrap();
        assert_eq!(turn.wait, Wait::Error);
        let turn = drive(&[], |game| async move {
            emit("x".repeat(OUTPUT));
            emit("y");
            game.party().controlled().await?;
            Ok(())
        })
        .unwrap();
        assert_eq!(turn.wait, Wait::Error);
        assert!(WAITING.take().is_none());
    }

    #[test]
    fn session_task_can_rearm_after_a_stale_menu_reader() {
        use crate::{
            INAPI_KEYBOARD_NEXT, INAPI_KEYBOARD_STOP, INAPI_KEYBOARD_WATCH,
            inapi::{KeyboardState, KeyboardWatch, encode},
        };
        let start = |game| async move {
            let input = SessionGame(game).input();
            let menu = input.watch().await?;
            assert_eq!(input.next(menu).await, Err(Error::Stale));
            let world = input.watch().await?;
            assert_ne!(menu, world);
            input.stop(world).await?;
            Ok(())
        };
        let resume = |key: u32, payload: Vec<u8>| {
            let mut frame = vec![0];
            frame.extend(key.to_le_bytes());
            frame.extend(payload);
            drive(&frame, start).unwrap().wait
        };
        let menu = KeyboardWatch { id: 1 };
        let world = KeyboardWatch { id: 2 };
        let watch = Wait::Inapi(INAPI_KEYBOARD_WATCH, vec![]);
        assert_eq!(drive(&[], start).unwrap().wait, watch);
        assert_eq!(
            resume(INAPI_KEYBOARD_WATCH, encode(Ok(menu))),
            Wait::Inapi(INAPI_KEYBOARD_NEXT, menu.bytes().unwrap().to_vec())
        );
        assert_eq!(
            resume(
                INAPI_KEYBOARD_NEXT,
                encode::<KeyboardState>(Err(Error::Stale))
            ),
            watch
        );
        assert_eq!(
            resume(INAPI_KEYBOARD_WATCH, encode(Ok(world))),
            Wait::Inapi(INAPI_KEYBOARD_STOP, world.bytes().unwrap().to_vec())
        );
        assert_eq!(resume(INAPI_KEYBOARD_STOP, encode(Ok(world))), Wait::Done);
    }

    #[test]
    fn health_cancellation_checks_owner_and_closes_the_reader_once() {
        use crate::{
            INAPI_HEALTH_SUBSCRIBE, INAPI_HEALTH_UNSUBSCRIBE, INAPI_PARTY_CONTROLLED,
            inapi::{
                Controlled, HealthCursor, HealthEvent, HealthSubscription, HealthUpdate, HitPoints,
                encode, encode_health_update,
            },
        };
        let start = |game: WorldGame| async move {
            let mut watch = game.party().controlled().await?.watch_health().await?;
            let expected = watch.cursor().subscription();
            assert_eq!(watch.unsubscribe().await, Err(Error::Unavailable));
            assert_eq!(watch.unsubscribe().await?, expected);
            assert_eq!(watch.unsubscribe().await?, expected);
            assert_eq!(watch.next().await, Err(Error::Stale));
            Ok(())
        };
        let resume = |key: u32, payload: Vec<u8>| {
            let mut frame = vec![0];
            frame.extend(key.to_le_bytes());
            frame.extend(payload);
            drive(&frame, start).unwrap().wait
        };
        let hero = Controlled {
            world: 1,
            player: 1,
            uuid: [1; 16],
            instance: u64::MAX,
            revision: 1,
            age_micros: 0,
        };
        let cursor = HealthCursor {
            world: hero.world,
            session: 2,
            id: 3,
            position: 0,
        };
        let baseline = HealthUpdate {
            cursor,
            event: HealthEvent::Snapshot(HitPoints {
                current: 3,
                maximum: 4,
            }),
        };
        assert_eq!(
            drive(&[], start).unwrap().wait,
            Wait::Inapi(INAPI_PARTY_CONTROLLED, vec![])
        );
        assert!(matches!(
            resume(INAPI_PARTY_CONTROLLED, encode(Ok(hero))),
            Wait::Inapi(INAPI_HEALTH_SUBSCRIBE, _)
        ));
        let id = cursor.subscription();
        let mut request = vec![0; HealthSubscription::SIZE];
        id.encode(&mut request).unwrap();
        assert_eq!(
            resume(
                INAPI_HEALTH_SUBSCRIBE,
                encode_health_update(Ok(Some(baseline)))
            ),
            Wait::Inapi(INAPI_HEALTH_UNSUBSCRIBE, request.clone())
        );
        let other = HealthSubscription {
            id: id.id + 1,
            ..id
        };
        assert_eq!(
            resume(INAPI_HEALTH_UNSUBSCRIBE, encode(Ok(other))),
            Wait::Inapi(INAPI_HEALTH_UNSUBSCRIBE, request)
        );
        assert_eq!(resume(INAPI_HEALTH_UNSUBSCRIBE, encode(Ok(id))), Wait::Done);
    }
}
