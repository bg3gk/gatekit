//! Read the running game and request actions through InAPI.
#![cfg_attr(
    feature = "guest",
    doc = "

Use [`crate::session_task`] and [`guest::SessionGame::input`] before loading a world.
[`crate::world_task`] and Rust Console tasks receive an asynchronous [`guest::Game`].
Select the character with [`guest::Party::controlled`] after world entry.
Use [`guest::Game::summary`] for a first observation and [`guest::Game::inspect`]
for a closer look. Register [`guest::Character::watch_health`] before a change,
read [`guest::HealthWatch::next`] and release it with [`guest::HealthWatch::unsubscribe`].
See [`guest::Transport`] for other runners."
)]
#![cfg_attr(
    not(target_arch = "wasm32"),
    doc = r#"

## Native Windows x64

Obtain a [`Game`] with [`Client::game`]. Use [`Game::creation`] for the main
menu and character editor. In an offline world with one local player, start
with [`Game::summary`]. Check each section for errors. Pass its hero's
[`Controlled::target`] to [`Game::inspect`] to page through mod publications.
[`Inspection::operations`] describes type support. Check the conditions on
the method before calling it. For two local journals see [`Game::split_screen`].

### Read a character

Call [`Party::controlled`] for the current selection.
Keep the returned [character](Character) to read it again after changing
control. Discard it when leaving the world. Each property call below is
independent. Use `snapshot` alone when you need both results.

```no_run
# fn query(client: gatekit_sdk::Client) -> Result<(), gatekit_sdk::inapi::Error> {
let game = client.game();
let hero = game.party().controlled()?;
let health = hero.health()?;
let position = hero.position()?;
let state = hero.snapshot()?;
client.log(&format!("{} HP at ({}, {}, {})", state.current, state.x, state.y, state.z));
let nearby = game.world().nearby(position, 15.0)?;
let containers = nearby.containers();
let characters = nearby.characters();
let states = characters.snapshots()?;
for (target, result) in characters.iter().zip(states) {
    client.log(&format!("{}: {result:?}", target.uuid()));
}
# Ok(())
# }
```

### Observe and act

For built-in commands see [`OPERATIONS`]. In a developer session use
`inapi.help` for live registrations and `inapi.help ["character.snapshot"]`
for one command. See [`crate::extensions`] to publish mod operations.

Subscribe before acting. Keep the target and request identity. Check
the effect independently of the receipt. For example, [`Character::open`]
starts a new Fair action. Keep the same key with [`Character::open_with`]
for repeatable delivery and examine [`Game::open_status`] after a lost reply.
Never submit a new action to find out whether the first ran.

For more workflows, start with the relevant context.

- [`Game`] owns party, Story, dialogue and trade readers.
- [`World::around`] tracks a moving selection. [`Combat::subscribe_ready`]
  supplies the initial reaction snapshot and subsequent changes.
- Use [`Game::ui`] to [find](Ui::find) a visual and [read](Ui::read) it
  by its original key. For virtualized lists, use [`Ui::items`] to inspect
  model data independently of visual children.
- Use [`Game::input`] for the keyboard, mouse and controller. Confirm the
  recipient and current bindings before sending input.
"#
)]

#[cfg(not(target_arch = "wasm32"))]
use crate::Client;
use crate::{
    INAPI_CHARACTER_HEALTH, INAPI_CHARACTER_POSITION, INAPI_CHARACTER_SNAPSHOT,
    INAPI_PARTY_CONTROLLED,
    services::{Field, Record},
};

/// A view of the current game through the calling mod's client.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy)]
pub struct Game(Client);

/// Party queries for the single local player.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy)]
pub struct Party(Client);

#[cfg(not(target_arch = "wasm32"))]
impl Client {
    /// Get the game context. A world need only be available when querying it.
    pub fn game(self) -> Game {
        Game(self)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Game {
    /// Access party queries without choosing a character.
    pub fn party(self) -> Party {
        Party(self.0)
    }
}

crate::__gatekit_record! {
    /// An owned observation. Later changes of control leave this value intact.
    Controlled {
        /// Session-local world generation from [`crate::WORLD_ENTER`].
        world: u64,
        /// Local client user ID.
        player: u32,
        /// Character UUID bytes in canonical order.
        uuid: [u8; 16],
        /// Opaque client entity handle including its salt. Valid only in this world.
        instance: u64,
        /// Monotonic sample sequence, independent of changes of control.
        revision: u64,
        /// Microseconds from the start of sampling until Host produced the reply.
        age_micros: u64,
    }
}

impl Controlled {
    /// Identify this character independently of selection and sample metadata.
    pub fn target(&self) -> Target {
        Target {
            world: self.world,
            uuid: self.uuid,
            instance: self.instance,
        }
    }

    /// Compare two observations from the same game session. A reload always
    /// invalidates the old instance, even if the UUID and handle recur.
    pub fn same_instance(&self, other: &Self) -> bool {
        self.target() == other.target()
    }

    /// Format the character UUID for comparison with game data.
    pub fn uuid(&self) -> String {
        self.target().uuid()
    }
}

mod shared;
pub use shared::{
    Error, ReactionCursor, ReactionSubscription, SUMMARY_VALUE, SummaryKey, Target, format_uuid,
};

#[cfg(feature = "guest")]
pub mod guest;

#[doc(hidden)]
pub mod task;

/// A saved selection with access to the original mod's client.
///
/// The [selection](Controlled) stays unchanged. Its revision and age describe
/// the selection read only. As with [the client](Client::new), stop issuing
/// queries when shutdown completes or initialization fails. Discard late replies.
///
/// To change the target, obtain another selection with [`Party::controlled`].
///
/// ```compile_fail,E0594
/// # fn replace(mut hero: gatekit_sdk::inapi::Character) {
/// hero.instance = 1;
/// # }
/// ```
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy)]
pub struct Character {
    client: Client,
    selection: Controlled,
}

#[cfg(not(target_arch = "wasm32"))]
impl std::ops::Deref for Character {
    type Target = Controlled;

    fn deref(&self) -> &Controlled {
        &self.selection
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl std::fmt::Debug for Character {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.selection.fmt(f)
    }
}

crate::__gatekit_record! {
    /// Ordinary hit points from the client, excluding temporary HP.
    Health {
        current: i32,
        maximum: i32,
        revision: u64,
        age_micros: u64,
    }
}

crate::__gatekit_record! {
    /// World coordinates in metres. The vertical axis is Y.
    Position {
        x: f32,
        y: f32,
        z: f32,
        revision: u64,
        age_micros: u64,
    }
}

crate::__gatekit_record! {
    /// One observation of [health](Health) and [position](Position).
    Snapshot {
        current: i32,
        maximum: i32,
        x: f32,
        y: f32,
        z: f32,
        revision: u64,
        age_micros: u64,
    }
}

// The same description is emitted in #[doc], which needs a literal.
macro_rules! steam_platform {
    () => {
        concat!("Steam ", reference_build!(), ", Vulkan or DX11.")
    };
}

/// Shared operation description for discovery and developer help.
#[derive(Clone, Copy, Debug)]
pub struct Operation {
    /// Accepts a character as a subject. This does not establish availability.
    pub character: bool,
    /// Full command name for the developer console and `inapi.help`.
    pub name: &'static str,
    /// Rust type that exposes this operation in the native API.
    pub owner: &'static str,
    /// Native method on [Self::owner]. This can differ from [Self::script_method].
    pub native_method: &'static str,
    /// Operation category or action mode.
    pub kind: &'static str,
    /// Supported game build and execution environment.
    pub platform: &'static str,
    /// Console argument names in order.
    pub parameters: &'static [&'static str],
    /// Public result name. See [Self::result] for its meaning.
    pub output_type: &'static str,
    /// For lists, fields of one observation. For streams, fields of the cursor.
    pub output_fields: &'static [Field],
    /// Short description shared by rustdoc, completion and live help.
    pub summary: &'static str,
    /// Prerequisites and lifetime of the inputs.
    pub conditions: &'static str,
    /// Interpretation and limits of a successful reply.
    pub result: &'static str,
    /// Known failures and uncertainties.
    pub errors: &'static str,
    /// Native Rust example with `game` and `client` in scope.
    pub example: &'static str,
    /// Console command. Replace sample identities with current observations.
    pub console_example: &'static str,
    /// A complete asynchronous Rust script, when exposed by the guest API.
    pub script: Option<&'static str>,
    /// Rust spelling for the guest method. It can differ from the command name.
    pub script_method: Option<&'static str>,
}

macro_rules! query {
    (@character Character, $method:ident) => { true };
    (@character AroundCharacters, $method:ident) => { true };
    (@character Game, snapshots) => { true };
    (@character Game, inspect) => { true };
    (@character $owner:ident, $method:ident) => { false };
    (@script) => { None };
    (@script $example:expr) => { Some(concat!(":task\n", $example)) };
    (@method $method:ident) => { None };
    (@method $method:ident $example:expr) => { Some(stringify!($method)) };
    (@name $output:ident) => { $output::LAYOUT.name };
    (@name $output:ident as $name:literal) => { $name };
    ($descriptor:ident, $owner:ident::$method:ident(&$this:ident $(, $arg:ident: $ty:ty)*) -> $return:ty $body:block
     command: $prefix:literal, parameters: $parameters:expr, args: $args:literal,
     output: $output:ident $(as $name:literal)?, summary: $summary:literal, conditions: $conditions:literal,
     result: $result:expr, errors: $errors:literal, example: $example:expr
     $(, guest: $ty_out:ty $guest:block, script: $script:expr)? $(,)?) => {
        query!(@emit $descriptor, $owner::$method(&$this $(, $arg: $ty)*) -> $return $body
            concat!($prefix, stringify!($method)), "query", $parameters, $output $(as $name)?, $summary, $example,
            concat!("Native Windows x64, Steam ", reference_build!(), ", Vulkan or DX11."),
            concat!("Requires one local player in an offline world after WORLD_ENTER returns. During a transition or save the query can be unavailable. ", $conditions),
            concat!($result, " Reads of published client data are non-atomic. The revision counts observations. age_micros measures elapsed microseconds since sampling began."),
            concat!("NoWorld means no active world. Unavailable means missing or unverifiable data. ", $errors),
            concat!($prefix, stringify!($method), $args)
            $(, guest: $ty_out $guest, script: $script)?
        );
    };
    (@emit $descriptor:ident, $owner:ident::$method:ident $arguments:tt $($rest:tt)*) => {
        query!(@methods $descriptor, $owner::$method as $method $arguments $($rest)*);
    };
    (@methods $descriptor:ident, $owner:ident::$native:ident as $method:ident $arguments:tt -> $return:ty $body:block
        $command:expr, $kind:literal, $parameters:expr, $output:ident $(as $name:literal)?, $summary:literal, $example:expr,
        $platform:expr, $conditions:expr, $result:expr, $errors:expr, $console_example:expr
        $(, guest: $ty_out:ty $guest:block, script: $script:expr)?
    ) => {
        #[doc = $summary]
        pub const $descriptor: Operation = Operation {
            character: query!(@character $owner, $native),
            name: $command,
            owner: stringify!($owner),
            native_method: stringify!($native),
            kind: $kind,
            platform: $platform,
            parameters: $parameters,
            output_type: query!(@name $output $(as $name)?),
            output_fields: $output::LAYOUT.fields,
            summary: $summary,
            conditions: $conditions,
            result: $result,
            errors: $errors,
            example: $example,
            console_example: $console_example,
            script: query!(@script $($script)?),
            script_method: query!(@method $method $($script)?),
        };

        $(
            #[cfg(feature = "guest")]
            impl<T: guest::Transport> guest::$owner<T> {
                #[doc = $summary]
                #[doc = $conditions]
                #[doc = $result]
                #[doc = "\n# Errors\n"]
                #[doc = $errors]
                #[doc = "\n# Console script\n\n~~~text\n:task"]
                #[doc = $script]
                #[doc = "~~~"]
                pub async fn $method $arguments -> Result<$ty_out, Error> $guest
            }
        )?

        #[cfg(not(target_arch = "wasm32"))]
        impl $owner {
            #[doc = $summary]
            #[doc = $platform]
            #[doc = $conditions]
            #[doc = $result]
            #[doc = "\n# Errors\n"]
            #[doc = $errors]
            #[doc = "\n# Example\n\n~~~no_run\n# fn query(client: gatekit_sdk::Client) -> Result<(), gatekit_sdk::inapi::Error> {\nlet game = client.game();"]
            #[doc = $example]
            #[doc = "# Ok(())\n# }\n~~~\n\nConsole example\n\n~~~text"]
            #[doc = $console_example]
            #[doc = "~~~"]
            pub fn $native $arguments -> Result<$return, Error> $body
        }
    };
}

macro_rules! selected {
    () => {
        "let hero = game.party().controlled().await?;\n"
    };
}

query! {
    CONTROLLED, Party::controlled(&self) -> Character {
        let selection: Controlled = read(self.0, INAPI_PARTY_CONTROLLED, &[])?;
        Ok(Character { client: self.0, selection })
    }
    command: "inapi.party.", parameters: &[], args: "",
    output: Controlled,
    summary: "Returns the character controlled by the local player.",
    conditions: "The SDL event thread must have confirmed a running world.",
    result: "Host checks two matching samples. Control changes leave old selections intact. Compare world, instance and UUID within one session to detect replacement or reload. JSON uses a canonical decimal string for instance.",
    errors: "Ambiguous means there is no unique selection. Stale means the observation is no longer valid.",
    example: "let hero = game.party().controlled()?;",
    guest: guest::Character<T> {
        let bytes = self.0.request(INAPI_PARTY_CONTROLLED, &[]).await?;
        Ok(guest::Character { client: self.0, selection: decode(&bytes)? })
    },
    script: concat!(selected!(), "emit(hero.uuid());"),
}

macro_rules! character_query {
    ($descriptor:ident, $key:ident, $method:ident -> $output:ident,
     summary: $summary:literal, result: $result:expr, example: $example:literal $(,)?) => {
        impl Reply for $output {
            fn valid(&self) -> bool {
                self.revision != 0
            }
        }
        query! {
            $descriptor, Character::$method(&self) -> $output {
                read_target(self.client, $key, self.target())
            }
            command: "inapi.character.", parameters: &["target"],
            args: r#" [{"world":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"}]"#,
            output: $output,
            summary: $summary,
            conditions: "Keep the original selection even after switching control. In the console use the result of inapi.party.controlled or a character row from inapi.world.nearby in this session. Keep instance as a canonical decimal string.",
            result: concat!($result, " Host checks two matching samples."),
            errors: "Stale means the world, UUID or instance changed. Changed means the two samples differed for the same identity.",
            example: concat!("let hero = game.party().controlled()?;\n", $example),
            guest: $output {
                let bytes = guest::request(self.client, $key, self.target()).await?;
                decode(&bytes)
            },
            script: concat!(selected!(), "let value = hero.", stringify!($method), "().await?;\nemit(format!(\"{value:?}\"));"),
        }
    };
}

macro_rules! health_result {
    () => {
        "The client health component supplies current and maximum integer HP, excluding temporary HP."
    };
}

macro_rules! position_result {
    () => {
        "The client transform supplies world coordinates in metres. X and Z are horizontal and Y is vertical."
    };
}

character_query! {
    HEALTH, INAPI_CHARACTER_HEALTH, health -> Health,
    summary: "Returns the saved character's hit points.",
    result: health_result!(),
    example: "let health = hero.health()?;",
}

character_query! {
    POSITION, INAPI_CHARACTER_POSITION, position -> Position,
    summary: "Returns the saved character's world position.",
    result: position_result!(),
    example: "let position = hero.position()?;",
}

character_query! {
    SNAPSHOT, INAPI_CHARACTER_SNAPSHOT, snapshot -> Snapshot,
    summary: "Returns hit points and position in one request.",
    result: concat!("One Host request checks the same target for both properties. ", health_result!(), " ", position_result!()),
    example: "let state = hero.snapshot()?;",
}

macro_rules! reference {
    ($name:ident, $doc:literal, $message:literal) => {
        crate::__gatekit_record! {
            #[doc = $doc]
            #[must_use = $message]
            $name { world: u64, session: u64, id: u64 }
        }

        impl $name {
            /// Only Host can verify ownership, identity and retention.
            pub fn valid(&self) -> bool {
                self.world != 0 && self.session != 0 && self.id != 0
            }
        }

        impl Reply for $name {
            fn valid(&self) -> bool {
                $name::valid(self)
            }
        }
    };
}

mod lists;
pub use lists::*;
mod summary;
pub use summary::*;
mod open;
pub use open::*;
mod reaction;
pub use reaction::*;
mod view;
pub use view::{PlayerView, VIEW};
mod ui;
pub use ui::*;
mod activation;
pub use activation::*;
#[cfg(not(target_arch = "wasm32"))]
mod cower;
mod health;
#[cfg(not(target_arch = "wasm32"))]
pub use cower::*;
#[cfg(not(target_arch = "wasm32"))]
mod dialogue;
#[cfg(not(target_arch = "wasm32"))]
pub use dialogue::*;
#[cfg(not(target_arch = "wasm32"))]
mod creation;
#[cfg(not(target_arch = "wasm32"))]
pub use creation::*;
#[cfg(not(target_arch = "wasm32"))]
mod split;
#[cfg(not(target_arch = "wasm32"))]
pub use split::*;
#[cfg(not(target_arch = "wasm32"))]
mod trade;
#[cfg(not(target_arch = "wasm32"))]
pub use trade::*;
#[cfg(not(target_arch = "wasm32"))]
mod check;
#[cfg(not(target_arch = "wasm32"))]
pub use check::*;
#[cfg(not(target_arch = "wasm32"))]
mod property;
#[cfg(not(target_arch = "wasm32"))]
pub use property::*;
mod input;
mod input_catalog;
mod keyboard;
pub use input::*;
pub use input_catalog::*;
pub use keyboard::*;
#[cfg(not(target_arch = "wasm32"))]
mod attack;
#[cfg(not(target_arch = "wasm32"))]
mod party_world;
#[cfg(not(target_arch = "wasm32"))]
mod server_watch;
#[cfg(not(target_arch = "wasm32"))]
pub use attack::*;
#[cfg(not(target_arch = "wasm32"))]
pub use party_world::*;
#[cfg(not(target_arch = "wasm32"))]
mod attack_roll;
#[cfg(not(target_arch = "wasm32"))]
pub use attack_roll::AttackRoll;
#[cfg(not(target_arch = "wasm32"))]
mod story_flag;
#[cfg(not(target_arch = "wasm32"))]
pub use story_flag::*;
#[cfg(not(target_arch = "wasm32"))]
mod status_change;
#[cfg(not(target_arch = "wasm32"))]
pub use status_change::*;
#[cfg(not(target_arch = "wasm32"))]
mod status_request;
#[cfg(not(target_arch = "wasm32"))]
pub use status_request::*;
#[cfg(not(target_arch = "wasm32"))]
mod spatial;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod wait;
pub use health::*;
#[cfg(not(target_arch = "wasm32"))]
pub use spatial::*;

/// Built-in developer commands compiled for this target. Use `inapi.help`
/// in a running session to discover published extensions and availability.
pub const OPERATIONS: &[Operation] = &[
    CONTROLLED,
    SUMMARY,
    INSPECT,
    HEALTH,
    HEALTH_SUBSCRIBE,
    HEALTH_NEXT,
    HEALTH_UNSUBSCRIBE,
    POSITION,
    SNAPSHOT,
    NEARBY,
    #[cfg(not(target_arch = "wasm32"))]
    SPATIAL_SUBSCRIBE,
    #[cfg(not(target_arch = "wasm32"))]
    SPATIAL_NEXT,
    #[cfg(not(target_arch = "wasm32"))]
    SPATIAL_UNSUBSCRIBE,
    SNAPSHOTS,
    OPEN,
    OPEN_STATUS,
    OPEN_CANCEL,
    OPEN_KEY,
    OPEN_WITH,
    REACTIONS,
    VIEW,
    INPUT_KEYBOARD,
    INPUT_KEYBOARD_WATCH,
    INPUT_KEYBOARD_NEXT,
    INPUT_KEYBOARD_STOP,
    INPUT_KEYBOARD_SEND,
    INPUT_KEYBOARD_STATUS,
    INPUT_KEYBOARD_CANCEL,
    INPUT_MOUSE,
    INPUT_MOUSE_WATCH,
    INPUT_MOUSE_NEXT,
    INPUT_MOUSE_STOP,
    INPUT_MOUSE_SEND,
    INPUT_MOUSE_STATUS,
    INPUT_MOUSE_CANCEL,
    INPUT_PAD,
    INPUT_PAD_WATCH,
    INPUT_PAD_NEXT,
    INPUT_PAD_STOP,
    INPUT_PAD_SEND,
    INPUT_PAD_STATUS,
    INPUT_PAD_CANCEL,
    INPUT_FOCUS,
    INPUT_FOCUS_WATCH,
    INPUT_FOCUS_NEXT,
    INPUT_FOCUS_STOP,
    INPUT_FOCUS_SEND,
    INPUT_FOCUS_STATUS,
    INPUT_FOCUS_CANCEL,
    UI_SURFACES,
    UI_FIND,
    UI_CHILDREN,
    UI_READ,
    UI_TABS,
    UI_ITEMS,
    UI_ITEM,
    UI_KEY,
    UI_ACTIVATE,
    UI_REVEAL,
    UI_MOVE_ITEM,
    UI_STATUS,
    UI_CANCEL,
    REACTION_SUBSCRIBE,
    REACTION_NEXT,
    REACTION_UNSUBSCRIBE,
    REACTION_KEY,
    REACTION_ACCEPT,
    REACTION_DECLINE,
    REACTION_STATUS,
    REACTION_CANCEL,
];

#[doc(hidden)]
pub fn encode<T: Record>(result: Result<T, Error>) -> Vec<u8> {
    let mut bytes = vec![0; 1 + T::LAYOUT.size];
    encode_fixed(result, &mut bytes);
    bytes
}

fn encode_fixed<T: Record>(result: Result<T, Error>, bytes: &mut [u8]) {
    match result {
        Ok(value) => {
            if value.encode(&mut bytes[1..]).is_none() {
                bytes[0] = Error::Unavailable as u8;
            }
        }
        Err(error) => bytes[0] = error as u8,
    }
}

#[doc(hidden)]
pub trait Reply: Record {
    fn valid(&self) -> bool;
}

impl Reply for Controlled {
    fn valid(&self) -> bool {
        self.world != 0
            && self.player != 0
            && self.instance != 0
            && self.revision != 0
            && self.uuid != [0; 16]
    }
}

fn decode<T: Reply>(bytes: &[u8]) -> Result<T, Error> {
    decode_fixed(bytes).ok_or(Error::Unavailable)?
}

fn payload(bytes: &[u8]) -> Result<&[u8], Error> {
    match bytes {
        [0, data @ ..] => Ok(data),
        [code] => Err(Error::from_status(*code).unwrap_or(Error::Unavailable)),
        _ => Err(Error::Unavailable),
    }
}

// A malformed row invalidates its whole envelope. A well-formed failure
// belongs to one target and must leave the remaining results intact.
#[doc(hidden)]
pub fn decode_fixed<T: Reply>(bytes: &[u8]) -> Option<Result<T, Error>> {
    if bytes.len() != 1 + T::LAYOUT.size {
        return None;
    }
    match bytes[0] {
        0 => Some(Ok(T::decode(&bytes[1..]).filter(Reply::valid)?)),
        code if bytes[1..].iter().all(|&byte| byte == 0) => Some(Err(Error::from_status(code)?)),
        _ => None,
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn read_target<T: Reply>(client: Client, key: u32, target: Target) -> Result<T, Error> {
    let mut bytes = [0; Target::SIZE];
    target.encode(&mut bytes).ok_or(Error::Invalid)?;
    read(client, key, &bytes)
}

#[cfg(not(target_arch = "wasm32"))]
fn read<T: Reply>(client: Client, key: u32, input: &[u8]) -> Result<T, Error> {
    // Fixed replies fit on the stack. Lists supply their own bounded buffers.
    const CAPACITY: usize = if OpenStatus::SIZE > ReactionStatus::SIZE {
        OpenStatus::SIZE
    } else {
        ReactionStatus::SIZE
    };
    const { assert!(T::LAYOUT.size <= CAPACITY) }
    let mut buffer = [0; 1 + CAPACITY];
    decode(request(
        client,
        key,
        input,
        &mut buffer[..1 + T::LAYOUT.size],
    )?)
}

#[cfg(not(target_arch = "wasm32"))]
fn request<'a>(
    Client(api): Client,
    key: u32,
    input: &[u8],
    bytes: &'a mut [u8],
) -> Result<&'a [u8], Error> {
    let len = unsafe {
        (api.read)(
            api.context,
            key,
            input.as_ptr(),
            input.len(),
            0,
            bytes.as_mut_ptr(),
            bytes.len(),
        )
    };
    bytes.get(..len).ok_or(Error::Unavailable)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HERO: Controlled = Controlled {
        world: (1 << 53) + 1,
        player: 1,
        uuid: 0x00112233_4455_6677_8899_aabbccddeeff_u128.to_be_bytes(),
        instance: (1 << 53) + 2,
        revision: u64::MAX,
        age_micros: 5,
    };

    #[test]
    fn wire_matches_the_published_header() {
        let bytes = encode(Ok(HERO));
        assert_eq!(bytes.len(), 53);
        assert_eq!(bytes[0], 0);
        assert_eq!(bytes[1..9], HERO.world.to_le_bytes());
        assert_eq!(bytes[9..13], HERO.player.to_le_bytes());
        assert_eq!(bytes[13..29], HERO.uuid);
        assert_eq!(bytes[29..37], HERO.instance.to_le_bytes());
        assert_eq!(bytes[37..45], HERO.revision.to_le_bytes());
        assert_eq!(bytes[45..53], HERO.age_micros.to_le_bytes());
        assert_eq!(decode(&bytes), Ok(HERO));
        assert_eq!(HERO.uuid(), "00112233-4455-6677-8899-aabbccddeeff");
    }

    #[test]
    fn target_uses_exact_instance_and_omits_selection_metadata() {
        for instance in [0, 108086395351860760, 108086395351860761, u64::MAX] {
            let selection = Controlled { instance, ..HERO };
            let mut raw = [0; 32];
            selection.target().encode(&mut raw).unwrap();
            assert_eq!(raw[..8], HERO.world.to_le_bytes());
            assert_eq!(raw[8..24], HERO.uuid);
            assert_eq!(raw[24..], instance.to_le_bytes());
            assert_eq!(Target::decode(&raw), Some(selection.target()));
            assert_eq!(Target::decode(&raw[..31]), None);
            assert_eq!(Target::decode(&[0; 33]), None);
        }
    }

    #[test]
    fn snapshot_combines_both_wire_payloads_with_one_stamp() {
        let health = Health {
            current: 0,
            maximum: 12,
            revision: 13,
            age_micros: 0,
        };
        let position = Position {
            x: -3.5,
            y: 0.0,
            z: 19.25,
            revision: 14,
            age_micros: 0,
        };
        let state = Snapshot {
            current: health.current,
            maximum: health.maximum,
            x: position.x,
            y: position.y,
            z: position.z,
            revision: 15,
            age_micros: 42,
        };
        let hp = encode(Ok(health));
        let xyz = encode(Ok(position));
        let both = encode(Ok(state));
        assert_eq!((hp.len(), xyz.len(), both.len()), (25, 29, 37));
        assert_eq!(both[0], 0);
        assert_eq!(both[1..9], hp[1..9]);
        assert_eq!(both[9..21], xyz[1..13]);
        assert_eq!(both[21..29], 15u64.to_le_bytes());
        assert_eq!(both[29..], 42u64.to_le_bytes());
        assert_eq!(decode(&hp), Ok(health));
        assert_eq!(decode(&xyz), Ok(position));
        assert_eq!(decode(&both), Ok(state));
        assert_eq!(decode::<Snapshot>(&hp), Err(Error::Unavailable));
        assert_eq!(decode::<Position>(&both), Err(Error::Unavailable));
    }

    #[test]
    fn absence_bad_stamp_and_invalid_positions_never_become_zero_data() {
        for error in [Error::NoWorld, Error::Unavailable, Error::Stale] {
            assert_eq!(
                decode::<Snapshot>(&encode::<Snapshot>(Err(error))),
                Err(error)
            );
        }
        let mut reply = [0; 37];
        assert_eq!(decode::<Snapshot>(&reply), Err(Error::Unavailable));
        reply[21] = 1;
        assert_eq!(decode::<Snapshot>(&reply).unwrap().current, 0);
        for invalid in [f32::INFINITY, f32::NEG_INFINITY, f32::NAN] {
            reply[9..13].copy_from_slice(&invalid.to_le_bytes());
            assert_eq!(decode::<Snapshot>(&reply), Err(Error::Unavailable));
            let position = Position {
                x: 0.,
                y: invalid,
                z: 0.,
                revision: 1,
                age_micros: 0,
            };
            assert_eq!(
                encode(Ok(position)),
                encode::<Position>(Err(Error::Unavailable))
            );
        }
    }

    #[test]
    fn missing_or_invalid_identity_never_yields_a_character() {
        for (code, error) in [
            (1, Error::NoWorld),
            (2, Error::Unavailable),
            (3, Error::Ambiguous),
            (4, Error::Stale),
        ] {
            let bytes = encode::<Controlled>(Err(error));
            assert_eq!(bytes[0], code);
            assert_eq!(bytes[1..], [0; Controlled::SIZE]);
            assert_eq!(decode::<Controlled>(&bytes), Err(error));
        }
        let mut bytes = encode(Ok(HERO));
        assert_eq!(decode::<Controlled>(&bytes[..52]), Err(Error::Unavailable));
        bytes[0] = 255;
        assert_eq!(decode::<Controlled>(&bytes), Err(Error::Unavailable));
        for invalid in [
            Controlled { world: 0, ..HERO },
            Controlled { player: 0, ..HERO },
            Controlled {
                instance: 0,
                ..HERO
            },
            Controlled {
                revision: 0,
                ..HERO
            },
            Controlled {
                uuid: [0; 16],
                ..HERO
            },
        ] {
            assert_eq!(
                decode::<Controlled>(&encode(Ok(invalid))),
                Err(Error::Unavailable)
            );
        }
    }

    #[test]
    fn later_samples_preserve_identity_only_within_the_same_world_and_instance() {
        let mut next = HERO;
        next.revision -= 1;
        next.age_micros += 1;
        assert!(next.same_instance(&HERO));
        next.world += 1;
        assert!(!next.same_instance(&HERO));
        next.world = HERO.world;
        next.instance -= 1;
        assert!(!next.same_instance(&HERO));
        next.instance = HERO.instance;
        next.uuid[0] += 1;
        assert!(!next.same_instance(&HERO));
    }
}
