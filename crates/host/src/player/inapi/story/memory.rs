//! Bounded reads in the current Story callback.
pub trait Memory {
    fn copy(&self, address: usize, out: &mut [u8]) -> bool;

    fn read<const N: usize>(&self, address: usize) -> Option<[u8; N]> {
        let mut out = [0; N];
        (address != 0 && address.checked_add(N).is_some() && self.copy(address, &mut out))
            .then_some(out)
    }

    fn pointer(&self, base: usize, offset: usize) -> Option<usize> {
        if base == 0 {
            return None;
        }
        let p = usize::from_le_bytes(self.read(base.checked_add(offset)?)?);
        (p != 0 && p.is_multiple_of(8)).then_some(p)
    }

    fn word(&self, base: usize, offset: usize) -> Option<u32> {
        Some(u32::from_le_bytes(self.read(base.checked_add(offset)?)?))
    }
}

pub struct Local;
impl Memory for Local {
    fn copy(&self, address: usize, out: &mut [u8]) -> bool {
        crate::player::world::local(address, out)
    }
}
const NAME_LIMIT: usize = 64;

pub(super) fn name(memory: &impl Memory, address: usize) -> Option<[u8; NAME_LIMIT]> {
    if let Some(text) = memory.read(address) {
        return Some(text);
    }
    // A name can end immediately before a page boundary.
    let mut text = [0; NAME_LIMIT];
    for (i, byte) in text.iter_mut().enumerate() {
        *byte = memory.read::<1>(address.checked_add(i)?)?[0];
        if *byte == 0 {
            break;
        }
    }
    Some(text)
}

pub(super) fn pointer(bytes: &[u8]) -> usize {
    usize::from_le_bytes(bytes[..8].try_into().unwrap())
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct World {
    server: usize,
    machine: usize,
    state: usize,
    world: usize,
    table: usize,
    status: u32,
    bit: u8,
    stable: bool,
}

impl World {
    // Saving may replace the Running state object while retaining the exact
    // server, state machine and ECS world. Both samples must be stable.
    pub(super) fn resumes(self, prior: Self) -> bool {
        self.stable
            && Self {
                state: prior.state,
                ..self
            } == prior
    }

    pub fn loaded(self, expected: usize) -> bool {
        self.stable && self.table == expected && self.status == 13 && self.bit == 1
    }
}

pub fn world(memory: &impl Memory, base: usize, offset: usize) -> Option<World> {
    let server = memory.pointer(base, offset)?;
    let machine = memory.pointer(server, 0xa0)?;
    let state = memory.pointer(machine, 8)?;
    let table = memory.pointer(state, 0)?.checked_sub(base)?;
    let status = memory.word(machine, 0x10)?;
    let world = memory.pointer(server, 0x2b0)?;
    let bit = memory.read::<1>(world.checked_add(0x191)?)?[0];
    let stable = memory.pointer(base, offset)? == server
        && memory.pointer(server, 0xa0)? == machine
        && memory.pointer(machine, 8)? == state
        && memory.word(machine, 0x10)? == status
        && memory.pointer(state, 0)?.checked_sub(base)? == table
        && memory.pointer(server, 0x2b0)? == world
        && memory.read::<1>(world.checked_add(0x191)?)?[0] == bit;
    Some(World {
        server,
        machine,
        state,
        world,
        table,
        status,
        bit,
        stable,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn saving_only_replaces_the_running_state_object() {
        let prior = World {
            server: 1,
            machine: 2,
            state: 3,
            world: 4,
            table: 5,
            status: 13,
            bit: 1,
            stable: true,
        };
        let resumed = World { state: 6, ..prior };
        assert!(resumed.resumes(prior));
        for changed in [
            World {
                world: 7,
                ..resumed
            },
            World {
                machine: 7,
                ..resumed
            },
            World {
                server: 7,
                ..resumed
            },
            World {
                table: 7,
                ..resumed
            },
            World {
                status: 12,
                ..resumed
            },
            World { bit: 0, ..resumed },
            World {
                stable: false,
                ..resumed
            },
        ] {
            assert!(!changed.resumes(prior));
        }
    }
}
