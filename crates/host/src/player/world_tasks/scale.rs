//! Drive the installed worker's ordinary session and world slots in order.
//! The benchmark supplies each wake to keep worker scheduling out of the clock.
use super::*;
use std::sync::atomic::Ordering::Release;

pub(in crate::player) struct Tasks {
    worker: Worker,
    slots: Vec<Slot>,
}

impl Tasks {
    pub(in crate::player) fn start(packages: &[&'static Context]) -> io::Result<Self> {
        let worker = Worker {
            world: 0.into(),
            wake: Wake::new()?,
        };
        let mut slots = Vec::new();
        for &ctx in packages {
            let mut slot = Slot {
                ctx,
                entry: Entry::Session,
                entered: None,
                task: None,
            };
            slot.dispatch(&worker);
            assert!(slot.task.is_none());
            slots.push(Slot {
                entry: Entry::World,
                entered: None,
                ..slot
            });
        }
        Ok(Self { worker, slots })
    }

    pub(in crate::player) fn enter(&mut self, world: u64) -> usize {
        self.worker.world.store(world, Release);
        self.slots
            .iter_mut()
            .map(|slot| {
                slot.dispatch(&self.worker);
                usize::from(slot.task.is_some())
            })
            .sum()
    }

    pub(in crate::player) fn deliver(&mut self, index: usize) -> bool {
        let slot = &mut self.slots[index];
        let old = slot.task.as_ref().map_or(0, |t| t.polls);
        slot.dispatch(&self.worker);
        slot.task.as_ref().is_some_and(|t| t.polls > old)
    }
}
