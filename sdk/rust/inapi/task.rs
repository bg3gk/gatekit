//! Binary exchange for installed session and world tasks. Empty input starts a task.
//! Resumes use the same zero byte, u32 key and SDK record as Console.
//! Outputs carry a tag, u16 UTF-8 byte count, text and (only for Inapi)
//! a u32 key and SDK record. All numbers are little endian.

const OUTPUT: usize = 2048;

#[derive(Debug, PartialEq)]
pub enum Wait {
    Done,
    Error,
    Inapi(u32, Vec<u8>),
}

#[derive(Debug, PartialEq)]
pub struct Turn {
    pub wait: Wait,
    pub output: String,
}

impl Turn {
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let (&tag, tail) = bytes.split_first()?;
        let (len, tail) = tail.split_first_chunk::<2>()?;
        let length = usize::from(u16::from_le_bytes(*len));
        if length > OUTPUT {
            return None;
        }
        let (text, data) = tail.split_at_checked(length)?;
        let wait = match tag {
            0 if data.is_empty() => Wait::Done,
            1 if data.is_empty() => Wait::Error,
            2 => {
                let (key, input) = data.split_first_chunk::<4>()?;
                Wait::Inapi(u32::from_le_bytes(*key), input.to_vec())
            }
            _ => return None,
        };
        Some(Self {
            wait,
            output: std::str::from_utf8(text).ok()?.to_owned(),
        })
    }

    #[cfg(any(test, target_arch = "wasm32"))]
    fn encode(&self, mut buffer: &mut [u8]) -> Option<i32> {
        use std::io::Write;
        if self.output.len() > OUTPUT {
            return None;
        }
        let size = buffer.len();
        let tag = match self.wait {
            Wait::Done => 0,
            Wait::Error => 1,
            Wait::Inapi(..) => 2,
        };
        buffer.write_all(&[tag]).ok()?;
        buffer
            .write_all(&(self.output.len() as u16).to_le_bytes())
            .ok()?;
        buffer.write_all(self.output.as_bytes()).ok()?;
        if let Wait::Inapi(key, input) = &self.wait {
            buffer.write_all(&key.to_le_bytes()).ok()?;
            buffer.write_all(input).ok()?;
        }
        i32::try_from(size - buffer.len()).ok()
    }
}

#[cfg(feature = "guest")]
mod driver;
#[cfg(feature = "guest")]
pub use driver::{SessionGame, WorldGame, emit};
#[cfg(all(feature = "guest", target_arch = "wasm32"))]
pub use driver::{poll, poll_session};

/// Start one asynchronous function at package startup, without waiting for
/// a world. Enable the SDK's `guest` feature and build a Wasm `cdylib`.
/// [SessionGame] provides input and UI observation. A [world task](crate::world_task)
/// can run alongside it with an independent store and input owner.
///
/// A world change invalidates input observations, watches and tickets.
/// The session task can obtain a fresh baseline and continue. Exit, a trap
/// or package replacement withdraws its pending input and releases its
/// holds. An action already delivered can still take effect. Host does
/// not restart the task on reload.
///
/// ```no_run
/// use gatekit_sdk::inapi::guest::{SessionGame, emit};
///
/// gatekit_sdk::session_task!(observe);
/// async fn observe(game: SessionGame) -> Result<(), String> {
///     let input = game.input();
///     let watch = input.watch().await?;
///     let first = input.next(watch).await?;
///     emit(format_args!("{} in world {}", first.surface_name()?, first.world));
///     input.stop(watch).await?;
///     Ok(())
/// }
/// ```
#[cfg(feature = "guest")]
#[macro_export]
macro_rules! session_task {
    ($run:path) => {
        #[cfg(target_arch = "wasm32")]
        #[unsafe(no_mangle)]
        pub extern "C" fn gatekit_session(length: i32) -> i32 {
            $crate::inapi::task::poll_session(length, $run)
        }
    };
}

/// Run one asynchronous function on each world entry in an installed Wasm
/// package. Enable the SDK's `guest` feature and use a `cdylib`. Host drops
/// the entire task on world exit, cancellation or package replacement.
/// A submitted action may still take effect after the task is gone.
///
/// ```no_run
/// use gatekit_sdk::inapi::guest::{WorldGame, emit};
///
/// gatekit_sdk::world_task!(run);
/// async fn run(game: WorldGame) -> Result<(), String> {
///     let hero = game.party().controlled().await?;
///     let hp = hero.health().await?;
///     emit(format_args!("{} has {} HP", hero.uuid(), hp.current));
///     Ok(())
/// }
/// ```
#[cfg(feature = "guest")]
#[macro_export]
macro_rules! world_task {
    ($run:path) => {
        #[cfg(target_arch = "wasm32")]
        #[unsafe(no_mangle)]
        pub extern "C" fn gatekit_world(length: i32) -> i32 {
            $crate::inapi::task::poll(length, $run)
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_world_exchange() {
        let mut buffer = [0; OUTPUT + 7];
        for wait in [Wait::Done, Wait::Error, Wait::Inapi(u32::MAX, vec![])] {
            let turn = Turn {
                wait,
                output: "λ".repeat(OUTPUT / 2),
            };
            let size = turn.encode(&mut buffer).unwrap() as usize;
            assert_eq!(Turn::decode(&buffer[..size]).unwrap(), turn);
            assert!(Turn::decode(&buffer[..size - 1]).is_none());
        }
        for invalid in [
            &[0, 1, 0, 255][..],
            &[1, 0, 0, 1],
            &[2, 0, 0, 1],
            &[3, 0, 0],
        ] {
            assert!(Turn::decode(invalid).is_none());
        }
        buffer[..3].copy_from_slice(&[0, 1, 8]);
        assert!(Turn::decode(&buffer[..OUTPUT + 4]).is_none());
    }
}
