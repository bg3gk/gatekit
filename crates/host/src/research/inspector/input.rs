//! The inspector chooses the caller. Requests and receipts use the same
//! checked records as native packages and asynchronous tasks.
use super::{canonical_uuid, decimal_id, ui};
use gatekit_sdk::{
    self as sdk,
    inapi::{
        Error, FocusRow, InputStatus, Key, KeyboardRequest, KeyboardState, KeyboardText,
        KeyboardWatch, MouseAction, MouseButton, MouseRequest, MouseState, PadAction, PadButton,
        PadRequest, PadSample, PadState, PadWatch, Reply, UiFocus, decode_fixed,
        decode_input_status, format_uuid,
    },
    services::Record,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

#[cfg(test)]
mod tests;

type Result<T> = std::result::Result<T, Error>;

pub(super) fn handles(name: &str) -> bool {
    name.starts_with("inapi.input.")
}

pub(super) fn available_without_world(name: &str) -> bool {
    handles(name) && !name.starts_with("inapi.input.focus")
}

pub(super) fn description() -> Value {
    let decimal = "canonical decimal u64 string";
    json!({
        "session":decimal, "world":decimal, "device":decimal, "revision":decimal,
        "id":decimal, "focus":decimal, "generation":decimal,
        "watch":"Keep the whole watch from .watch for .next or .stop.",
        "ticket":"Keep the whole ticket from .send for .status or .cancel. Check the game effect separately.",
        "state":"Pass the complete read or .next result unchanged. Use the same connection, or the same Console. Only an explicit short form requests a fresh observation."
    })
}

mod decimal {
    use super::*;
    pub(super) fn serialize<S: serde::Serializer>(
        n: &u64,
        s: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        s.collect_str(n)
    }
    pub(super) fn deserialize<'de, D: serde::Deserializer<'de>>(
        d: D,
    ) -> std::result::Result<u64, D::Error> {
        decimal_id(&String::deserialize(d)?)
            .ok_or_else(|| serde::de::Error::custom("Expected a canonical decimal u64 string"))
    }
}

mod surface {
    use super::*;
    pub(super) fn serialize<S: serde::Serializer>(
        name: &[u8; 64],
        s: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        let name = std::str::from_utf8(name).map_err(serde::ser::Error::custom)?;
        s.serialize_str(name.trim_end_matches('\0'))
    }
    pub(super) fn deserialize<'de, D: serde::Deserializer<'de>>(
        d: D,
    ) -> std::result::Result<[u8; 64], D::Error> {
        let name = String::deserialize(d)?;
        if name.is_empty() || name.len() > 64 || name.contains('\0') {
            return Err(serde::de::Error::custom("Invalid surface"));
        }
        let mut bytes = [0; 64];
        bytes[..name.len()].copy_from_slice(name.as_bytes());
        Ok(bytes)
    }
}

// Require each field in both directions. Adding a field to an SDK state
// breaks compilation until the command also preserves it.
macro_rules! state {
    ($name:ident, $sdk:ident, $($(#[$attr:meta])* $field:ident: $ty:ty),+ $(,)?) => {
        #[derive(Serialize, Deserialize)]
        #[serde(deny_unknown_fields)]
        struct $name {
            #[serde(with="decimal")] session:u64,
            #[serde(with="decimal")] world:u64,
            #[serde(with="decimal")] device:u64,
            #[serde(with="decimal")] revision:u64,
            local:u32,
            $($(#[$attr])* $field:$ty),+
        }
        impl From<$sdk> for $name {
            fn from($sdk {session,world,device,revision,local,$($field),+}:$sdk) -> Self {
                Self{session,world,device,revision,local,$($field),+}
            }
        }
        impl From<$name> for $sdk {
            fn from($name {session,world,device,revision,local,$($field),+}:$name) -> Self {
                Self{session,world,device,revision,local,$($field),+}
            }
        }
    };
}

state!(Keyboard, KeyboardState,
    #[serde(with="surface")] surface:[u8;64],
    #[serde(with="decimal")] focus:u64,
    page:u8
);
state!(Mouse, MouseState,
    #[serde(with="surface")] surface:[u8;64],
    #[serde(with="decimal")] focus:u64,
    width:u32, height:u32, x:u32, y:u32, buttons:u8
);
state!(Pad, PadState,
    slot:u8, layout:u8, opened:u8, buttons:u32, left_x:i16, left_y:i16,
    right_x:i16, right_y:i16, left_trigger:i16, right_trigger:i16
);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Focus {
    key: ui::Key,
    #[serde(with = "decimal")]
    session: u64,
    #[serde(with = "decimal")]
    world: u64,
    #[serde(with = "decimal")]
    device: u64,
    #[serde(with = "decimal")]
    revision: u64,
    player: u32,
    actor: String,
    focused: bool,
}

impl Focus {
    fn parse(self) -> Result<UiFocus> {
        Ok(UiFocus {
            key: self.key.parse().ok_or(Error::Invalid)?,
            actor: canonical_uuid(&self.actor).ok_or(Error::Invalid)?,
            player: self.player,
            focused: self.focused,
            session: self.session,
            world: self.world,
            device: self.device,
            revision: self.revision,
        })
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Recipient<Row, Short> {
    Observed(Row),
    Resolve(Short),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Chord {
    key: String,
    #[serde(default)]
    modifiers: Vec<String>,
    #[serde(default)]
    hold: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Button {
    Left,
    Middle,
    Right,
    X1,
    X2,
}
impl From<Button> for MouseButton {
    fn from(b: Button) -> Self {
        match b {
            Button::Left => Self::Left,
            Button::Middle => Self::Middle,
            Button::Right => Self::Right,
            Button::X1 => Self::X1,
            Button::X2 => Self::X2,
        }
    }
}
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Gesture {
    Move(u32, u32),
    Relative(i32, i32),
    Down(Button),
    Up(Button),
    DoubleClick(Button),
    Wheel(i32, i32),
}
impl From<Gesture> for MouseAction {
    fn from(action: Gesture) -> Self {
        match action {
            Gesture::Move(x, y) => Self::Move(x, y),
            Gesture::Relative(x, y) => Self::Relative(x, y),
            Gesture::Down(b) => Self::Down(b.into()),
            Gesture::Up(b) => Self::Up(b.into()),
            Gesture::DoubleClick(b) => Self::DoubleClick(b.into()),
            Gesture::Wheel(x, y) => Self::Wheel(x, y),
        }
    }
}
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Controls {
    Connect,
    Disconnect,
    Tap(String),
    Set(Sample),
}
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Sample {
    buttons: u32,
    left_x: i16,
    left_y: i16,
    right_x: i16,
    right_y: i16,
    left_trigger: i16,
    right_trigger: i16,
}
impl Controls {
    fn action(self) -> Result<PadAction> {
        Ok(match self {
            Self::Connect => PadAction::Connect,
            Self::Disconnect => PadAction::Disconnect,
            Self::Tap(name) => PadAction::Tap(PadButton::named(&name).ok_or(Error::Invalid)?),
            Self::Set(Sample {
                buttons,
                left_x,
                left_y,
                right_x,
                right_y,
                left_trigger,
                right_trigger,
            }) => PadAction::Set(PadSample {
                buttons,
                left_x,
                left_y,
                right_x,
                right_y,
                left_trigger,
                right_trigger,
            }),
        })
    }
}

#[derive(Deserialize, Serialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Ticket,
    Watch,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Handle {
    #[serde(with = "decimal")]
    session: u64,
    source: String,
    kind: Kind,
    #[serde(with = "decimal")]
    id: u64,
}

fn split(name: &str) -> (&str, &str) {
    let short = name.strip_prefix("inapi.input.").unwrap_or_default();
    short.split_once('.').unwrap_or((short, ""))
}

// Check duplicate keys before conversion to Value, including inside
// the observed recipient and the operation-specific argument.
pub(super) fn check(name: &str, bytes: &[u8], envelope: bool) -> serde_json::Result<()> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Call<T> {
        #[serde(rename = "op")]
        _op: String,
        #[serde(rename = "name")]
        _name: String,
        #[serde(rename = "args")]
        _args: T,
    }
    fn parse<T: DeserializeOwned>(bytes: &[u8], envelope: bool) -> serde_json::Result<()> {
        if envelope {
            serde_json::from_slice::<Call<T>>(bytes)?;
        } else {
            serde_json::from_slice::<T>(bytes)?;
        }
        Ok(())
    }
    match split(name) {
        ("keyboard" | "mouse", "" | "watch") => parse::<[(); 0]>(bytes, envelope),
        ("pad", "" | "watch") => parse::<[u8; 1]>(bytes, envelope),
        ("focus", "" | "watch") => parse::<[ui::Key; 1]>(bytes, envelope),
        ("keyboard", "send") => parse::<(Recipient<Keyboard, String>, Chord)>(bytes, envelope),
        ("mouse", "send") => parse::<(Recipient<Mouse, String>, Vec<Gesture>)>(bytes, envelope),
        ("pad", "send") => parse::<(Recipient<Pad, u8>, Controls)>(bytes, envelope),
        ("focus", "send") => parse::<(Recipient<Focus, ui::Key>, String)>(bytes, envelope),
        (_, "next" | "stop" | "status" | "cancel") => parse::<[Handle; 1]>(bytes, envelope),
        _ => Err(serde::de::Error::custom("Unknown input operation")),
    }
}

struct Commands {
    read: u32,
    watch: u32,
    next: u32,
    stop: u32,
    send: u32,
    status: u32,
    cancel: u32,
}
fn commands(source: &str) -> Result<Commands> {
    Ok(match source {
        "keyboard" => Commands {
            read: sdk::INAPI_KEYBOARD_READ,
            watch: sdk::INAPI_KEYBOARD_WATCH,
            next: sdk::INAPI_KEYBOARD_NEXT,
            stop: sdk::INAPI_KEYBOARD_STOP,
            send: sdk::INAPI_KEYBOARD_SUBMIT,
            status: sdk::INAPI_KEYBOARD_STATUS,
            cancel: sdk::INAPI_KEYBOARD_CANCEL,
        },
        "mouse" => Commands {
            read: sdk::INAPI_MOUSE_READ,
            watch: sdk::INAPI_MOUSE_WATCH,
            next: sdk::INAPI_MOUSE_NEXT,
            stop: sdk::INAPI_MOUSE_STOP,
            send: sdk::INAPI_MOUSE_SUBMIT,
            status: sdk::INAPI_MOUSE_STATUS,
            cancel: sdk::INAPI_MOUSE_CANCEL,
        },
        "pad" => Commands {
            read: sdk::INAPI_PAD_READ,
            watch: sdk::INAPI_PAD_WATCH,
            next: sdk::INAPI_PAD_NEXT,
            stop: sdk::INAPI_PAD_STOP,
            send: sdk::INAPI_PAD_SUBMIT,
            status: sdk::INAPI_PAD_STATUS,
            cancel: sdk::INAPI_PAD_CANCEL,
        },
        "focus" => Commands {
            read: sdk::INAPI_FOCUS_READ,
            watch: sdk::INAPI_FOCUS_WATCH,
            next: sdk::INAPI_FOCUS_NEXT,
            stop: sdk::INAPI_FOCUS_STOP,
            send: sdk::INAPI_KEYBOARD_TEXT,
            status: sdk::INAPI_INPUT_STATUS,
            cancel: sdk::INAPI_INPUT_CANCEL,
        },
        _ => return Err(Error::Invalid),
    })
}

fn parse<T: DeserializeOwned>(value: &Value) -> Result<T> {
    T::deserialize(value).map_err(|_| Error::Invalid)
}

fn encode<T: Record>(record: T) -> Result<Vec<u8>> {
    let mut buf = vec![0; T::LAYOUT.size];
    record.encode(&mut buf).ok_or(Error::Invalid)?;
    Ok(buf)
}

fn decode<T: Reply>(bytes: &[u8]) -> Result<T> {
    decode_fixed(bytes).ok_or(Error::Unavailable)?
}

fn state(source: &str, bytes: &[u8], slot: Option<u8>) -> Result<Value> {
    Ok(match source {
        "keyboard" => json!(Keyboard::from(decode::<KeyboardState>(bytes)?)),
        "mouse" => json!(Mouse::from(decode::<MouseState>(bytes)?)),
        "pad" => {
            let row = decode::<PadState>(bytes)?;
            if Some(row.slot) != slot {
                return Err(Error::Stale);
            }
            json!(Pad::from(row))
        }
        "focus" => {
            let row = decode::<FocusRow>(bytes)?
                .focus()
                .ok_or(Error::Unavailable)?;
            json!({
                "key":ui::visual_key(row.key), "actor":format_uuid(row.actor), "player":row.player,
                "world":row.world.to_string(),"session":row.session.to_string(),"revision":row.revision.to_string(),
                "device":row.device.to_string(),"focused":row.focused,
            })
        }
        _ => return Err(Error::Invalid),
    })
}

impl Handle {
    // All input handles carry one serial. The pad wire also checks the
    // slot encoded in the low bit of that serial.
    fn from_reply(
        session: u64,
        source: &str,
        kind: Kind,
        slot: Option<u8>,
        bytes: &[u8],
    ) -> Result<Self> {
        let malformed = if kind == Kind::Ticket {
            Error::OutcomeUnknown
        } else {
            Error::Unavailable
        };
        let id = if source == "pad" {
            let row = decode_fixed::<PadWatch>(bytes).ok_or(malformed)??;
            if Some(row.slot) != slot {
                return Err(malformed);
            }
            row.id
        } else {
            decode_fixed::<KeyboardWatch>(bytes).ok_or(malformed)??.id
        };
        Ok(Self {
            session,
            source: source.into(),
            kind,
            id,
        })
    }

    fn slot(&self) -> Option<u8> {
        (self.source == "pad").then_some((self.id & 1) as u8)
    }

    fn bytes(&self, session: u64, source: &str, kind: Kind) -> Result<Vec<u8>> {
        if self.session != session || self.source != source || self.kind != kind {
            return Err(Error::Stale);
        }
        if let Some(slot) = self.slot() {
            let row = PadWatch { slot, id: self.id };
            if !row.valid() {
                return Err(Error::Invalid);
            }
            encode(row)
        } else {
            let row = KeyboardWatch { id: self.id };
            if !row.valid() {
                return Err(Error::Invalid);
            }
            encode(row)
        }
    }
}

pub(super) fn query(
    name: &str,
    args: &[Value],
    session: u64,
    mut invoke: impl FnMut(u32, &[u8]) -> Result<Vec<u8>>,
) -> Result<Value> {
    let (source, op) = split(name);
    let keys = commands(source)?;
    match (op, args) {
        ("" | "watch", _) => {
            let (request, slot) = match (source, args) {
                ("keyboard" | "mouse", []) => (vec![], None),
                ("pad", [value]) => {
                    let slot: u8 = parse(value)?;
                    if slot > 1 {
                        return Err(Error::Invalid);
                    }
                    (vec![slot], Some(slot))
                }
                ("focus", [value]) => {
                    let key = ui::key(value)
                        .filter(|key| key.valid())
                        .ok_or(Error::Invalid)?;
                    (encode(key)?, None)
                }
                _ => return Err(Error::Invalid),
            };
            if op == "watch" {
                let bytes = invoke(keys.watch, &request)?;
                Ok(json!(Handle::from_reply(
                    session,
                    source,
                    Kind::Watch,
                    slot,
                    &bytes
                )?))
            } else {
                let bytes = invoke(keys.read, &request)?;
                if source == "focus" {
                    let row = decode::<FocusRow>(&bytes)?
                        .focus()
                        .ok_or(Error::Unavailable)?;
                    if Some(row.key) != ui::key(&args[0]) {
                        return Err(Error::Stale);
                    }
                }
                state(source, &bytes, slot)
            }
        }
        ("send", [target, action]) => {
            let mut slot = None;
            let request = match source {
                "keyboard" if (target.is_object() || target.is_string()) && action.is_object() => {
                    let chord: Chord = parse(action)?;
                    let key = Key::named(&chord.key).ok_or(Error::Invalid)?;
                    let modifiers = chord
                        .modifiers
                        .iter()
                        .map(|name| Key::named(name).ok_or(Error::Invalid))
                        .collect::<Result<Vec<_>>>()?;
                    let row = match parse::<Recipient<Keyboard, String>>(target)? {
                        Recipient::Observed(row) => row.into(),
                        Recipient::Resolve(name) => {
                            // A short command resolves the live recipient once.
                            // The full state still goes through normal authorization.
                            let row: KeyboardState = decode(&invoke(keys.read, &[])?)?;
                            if row.surface_name()? != name {
                                return Err(Error::Stale);
                            }
                            row
                        }
                    };
                    encode(KeyboardRequest::new(row, &modifiers, key, chord.hold)?)?
                }
                "mouse" if target.is_object() || target.is_string() => {
                    let actions = parse::<Vec<Gesture>>(action)?
                        .into_iter()
                        .map(MouseAction::from)
                        .collect::<Vec<_>>();
                    let row = match parse::<Recipient<Mouse, String>>(target)? {
                        Recipient::Observed(row) => row.into(),
                        Recipient::Resolve(name) => {
                            let row: MouseState = decode(&invoke(keys.read, &[])?)?;
                            if row.surface_name()? != name {
                                return Err(Error::Stale);
                            }
                            row
                        }
                    };
                    encode(MouseRequest::new(row, &actions)?)?
                }
                "pad" if target.is_object() || target.is_u64() => {
                    let pad: PadState = match parse::<Recipient<Pad, u8>>(target)? {
                        Recipient::Observed(row) => row.into(),
                        Recipient::Resolve(index) if index < 2 && action == "connect" => {
                            let row: PadState = decode(&invoke(keys.read, &[index])?)?;
                            if row.slot != index || row.device != 0 {
                                return Err(Error::Stale);
                            }
                            row
                        }
                        _ => return Err(Error::Invalid),
                    };
                    slot = Some(pad.slot);
                    encode(PadRequest::new(pad, parse::<Controls>(action)?.action()?)?)?
                }
                "focus" if target.is_object() => {
                    let row = match parse::<Recipient<Focus, ui::Key>>(target)? {
                        Recipient::Observed(row) if target["key"].is_object() => row.parse()?,
                        Recipient::Resolve(key) => {
                            let key = key
                                .parse()
                                .filter(|key| key.valid())
                                .ok_or(Error::Invalid)?;
                            let row = decode::<FocusRow>(&invoke(keys.read, &encode(key)?)?)?
                                .focus()
                                .ok_or(Error::Unavailable)?;
                            if row.key != key {
                                return Err(Error::Stale);
                            }
                            row
                        }
                        _ => return Err(Error::Invalid),
                    };
                    encode(KeyboardText::new(
                        row,
                        action.as_str().ok_or(Error::Invalid)?,
                    )?)?
                }
                _ => return Err(Error::Invalid),
            };
            let bytes = invoke(keys.send, &request)?;
            Ok(json!(Handle::from_reply(
                session,
                source,
                Kind::Ticket,
                slot,
                &bytes
            )?))
        }
        ("next" | "stop" | "status" | "cancel", [arg]) if arg.is_object() => {
            let handle: Handle = parse(arg)?;
            let (key, kind) = match op {
                "next" => (keys.next, Kind::Watch),
                "stop" => (keys.stop, Kind::Watch),
                "status" => (keys.status, Kind::Ticket),
                _ => (keys.cancel, Kind::Ticket),
            };
            let bytes = invoke(key, &handle.bytes(session, source, kind)?)?;
            match op {
                "next" => state(source, &bytes, handle.slot()),
                "status" => Ok(match decode_input_status(&bytes)? {
                    InputStatus::Pending => json!({"status":"Pending"}),
                    InputStatus::Held => json!({"status":"Held"}),
                    InputStatus::Released => json!({"status":"Released"}),
                    InputStatus::Rejected(error) => {
                        json!({"status":"Rejected","error":error.as_str()})
                    }
                    InputStatus::Unknown => json!({"status":"Unknown"}),
                }),
                _ => {
                    let echo = Handle::from_reply(session, source, kind, handle.slot(), &bytes)?;
                    if echo.id != handle.id {
                        return Err(Error::Stale);
                    }
                    Ok(json!(echo))
                }
            }
        }
        _ => Err(Error::Invalid),
    }
}
