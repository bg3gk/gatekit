//! One future and one outstanding InAPI wait per Host-owned Wasm store.
//! No executor, waker or reference crosses the memory boundary.
use crate::{Value, json};
use gatekit_sdk::inapi::guest::{Game, Transport};
pub use gatekit_sdk::inapi::{
    ACCEPT, ACTIVATION_CONFIRMED, ANSWER_ALLOWED, ActivationKey, ActivationStatus,
    ActivationTicket, DECLINE, Error as InApiError, HealthEvent, HealthUpdate, HitPoints,
    InputStatus, Key, KeyStatus, KeyTicket, KeyboardPage, KeyboardState, KeyboardWatch,
    MouseAction, MouseButton, MouseState, MouseStatus, MouseTicket, MouseWatch, NO, OpenKey,
    OpenStatus, OpenTicket, PadAction, PadButton, PadSample, PadState, PadStatus, PadTicket,
    PadWatch, REACTION_CONFIRMED, ReactionEvent, ReactionKey, ReactionRequest, ReactionStatus,
    ReactionTicket, ReactionUpdate, UNKNOWN, UiDispatch, UiFocus, UiFocusWatch, UiInput,
    UiInputTicket, UiItem, UiItemKey, UiItemScope, UiItemSource, UiItemVisual, UiItems, UiKey,
    UiViewport, YES,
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

const OUTPUT: usize = 2048;
#[cfg(any(test, target_arch = "wasm32"))]
type Task = Pin<Box<dyn Future<Output = Result<(), String>>>>;

enum Delivery {
    Event(Value),
    InApi(u32, Vec<u8>),
}

#[cfg(test)]
impl From<Value> for Delivery {
    fn from(value: Value) -> Self {
        Self::Event(value)
    }
}

/// Zero cannot begin a JSON event. Carry SDK records directly so even
/// a full nearby list fits the guest buffer without a JSON byte array.
impl TryFrom<&[u8]> for Delivery {
    type Error = InApiError;

    fn try_from(bytes: &[u8]) -> Result<Self, Self::Error> {
        if let Some(frame) = bytes.strip_prefix(&[0]) {
            let (key, payload) = frame.split_first_chunk::<4>().ok_or(InApiError::Invalid)?;
            return Ok(Self::InApi(u32::from_le_bytes(*key), payload.to_vec()));
        }
        serde_json::from_slice(bytes)
            .map(Self::Event)
            .map_err(|_| InApiError::Invalid)
    }
}

#[derive(Default)]
struct Turn {
    delivery: Option<Delivery>,
    request: Option<Value>,
    output: String,
    overflow: bool,
}

thread_local! {
    #[cfg(any(test, target_arch = "wasm32"))]
    static FUTURE: RefCell<Option<Task>> = const { RefCell::new(None) };
    static TURN: RefCell<Turn> = RefCell::default();
}

impl Write for Turn {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if s.len() > OUTPUT - self.output.len() {
            return Err(fmt::Error);
        }
        self.output.push_str(s);
        Ok(())
    }
}

/// Append a line to this poll's result. An oversized result fails the task.
pub fn emit(value: impl Display) {
    TURN.with_borrow_mut(|turn| {
        let separator = if turn.output.is_empty() { "" } else { "\n" };
        if write!(turn, "{separator}{value}").is_err() {
            turn.overflow = true;
        }
    });
}

/// Start an exact-key listener and await Ready.
pub async fn event(name: &str, generation: u32, key: Value) -> Result<Value, String> {
    wait(json!({"wait":"event", "args":[name,generation,key]})).await
}

/// Subscribe to a linked query and await its Snapshot. A scalar at or above
/// the minimum matches. Pass a decimal string for a 64-bit field.
pub async fn watch(
    name: &str,
    generation: u32,
    key: Value,
    field: &str,
    minimum: impl Into<Value>,
) -> Result<Value, String> {
    wait(json!({"wait":"watch", "args":[name,generation,key,field,minimum.into()]})).await
}

/// Await a fact or a threshold crossing on this task's subscription.
pub async fn next() -> Result<Value, String> {
    wait(json!({"wait":"next"})).await
}

/// Await entry into a new world. Subscribe again with a fresh key.
pub async fn world() -> Result<Value, String> {
    wait(json!({"wait":"world"})).await
}

/// Transport for a single Host-owned task. The Host binds all operations
/// to the task generation and releases its reader when the task exits.
#[derive(Clone, Copy)]
pub struct Console;

/// Read from the task's live session. Selecting again follows the player
/// after a focus change. A saved character keeps its original identity.
pub fn game() -> Game<Console> {
    Game(Console)
}

impl Transport for Console {
    async fn request(self, key: u32, input: &[u8]) -> Result<Vec<u8>, InApiError> {
        match exchange(json!({"wait":"inapi","args":[key,input]})).await {
            Delivery::InApi(received, bytes) if received == key => Ok(bytes),
            Delivery::InApi(..) => Err(InApiError::Stale),
            Delivery::Event(row) if row["event"] == "WorldLeft" => Err(InApiError::NoWorld),
            Delivery::Event(_) => Err(InApiError::Unavailable),
        }
    }
}

async fn wait(request: Value) -> Result<Value, String> {
    let Delivery::Event(row) = exchange(request).await else {
        return Err("Unexpected InAPI delivery".into());
    };
    match row["event"].as_str() {
        Some(name @ ("WorldLeft" | "Gap" | "Ended")) => Err(match row["reason"].as_str() {
            Some(reason) => format!("{name}: {reason}"),
            None => name.to_owned(),
        }),
        Some("Fact" | "Ready" | "Snapshot" | "Entered" | "Left" | "WorldEntered") => Ok(row),
        _ => Err("Unexpected InAPI delivery".into()),
    }
}

async fn exchange(request: Value) -> Delivery {
    let mut request = Some(request);
    poll_fn(move |_| {
        TURN.with_borrow_mut(|turn| {
            if let Some(request) = request.take() {
                assert!(turn.request.replace(request).is_none(), "Concurrent waits");
                return Poll::Pending;
            }
            Poll::Ready(turn.delivery.take().expect("Missing InAPI delivery"))
        })
    })
    .await
}

#[cfg(any(test, target_arch = "wasm32"))]
fn failure(message: &str) -> Value {
    json!({"wait":"error","output":message})
}

#[cfg(any(test, target_arch = "wasm32"))]
fn drive<F>(row: impl Into<Delivery>, start: impl FnOnce(Value) -> F) -> Value
where
    F: Future<Output = Result<(), String>> + 'static,
{
    let mut future = match (FUTURE.take(), row.into()) {
        (None, Delivery::Event(row)) if row["event"] == "Start" => Box::pin(start(row)) as Task,
        (_, Delivery::Event(row)) if row["event"] == "Start" => {
            return failure("Unexpected task start");
        }
        (Some(future), row) => {
            TURN.with_borrow_mut(|turn| turn.delivery = Some(row));
            future
        }
        _ => return failure("Unexpected task start"),
    };
    // Host schedules the next poll only for the request returned below.
    let result = future
        .as_mut()
        .poll(&mut Context::from_waker(Waker::noop()));
    let turn = TURN.take();
    if turn.overflow {
        return failure("Task output exceeds 2048 bytes");
    }
    let mut reply = match (result, turn.request) {
        (Poll::Pending, Some(request)) if turn.delivery.is_none() => {
            FUTURE.set(Some(future));
            request
        }
        (Poll::Ready(Ok(())), None) => json!({"wait":"done"}),
        (Poll::Ready(Err(e)), None) if e.len() <= OUTPUT => return failure(&e),
        (Poll::Ready(Err(_)), None) => return failure("Task error exceeds 2048 bytes"),
        _ => return failure("Expected one sequential InAPI wait"),
    };
    reply["output"] = Value::String(turn.output);
    reply
}

#[cfg(target_arch = "wasm32")]
#[doc(hidden)]
pub fn poll<F>(len: i32, start: impl FnOnce(Value) -> F) -> i32
where
    F: Future<Output = Result<(), String>> + 'static,
{
    gatekit_sdk::services::wasm::enter(|bytes| {
        let input = Delivery::try_from(bytes.get(..usize::try_from(len).ok()?)?).ok()?;
        let mut output = std::io::Cursor::new(bytes);
        serde_json::to_writer(&mut output, &drive(input, start)).ok()?;
        i32::try_from(output.position()).ok()
    })
}

#[cfg(test)]
mod tests;
