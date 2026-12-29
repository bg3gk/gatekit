//! Console-specific input rows and transitions between package streams
//! and the built-in guest transport.
use super::*;
use gatekit_sdk as sdk;

#[cfg(test)]
mod tests;

impl Task {
    pub(super) fn context(&mut self, input: &mut Value) -> Selection {
        // Start and WorldEntered already need this read. Reuse it only
        // for the first call in that same poll.
        let selection = self.info.game.selection();
        input["world"] = json!(self.info.game.world.to_string());
        input["controlled"] = json!(
            selection
                .ok()
                .map(|t| json!({"uuid":t.uuid,"instance":t.instance.to_string()}))
        );
        selection
    }

    pub(super) fn request(
        &mut self,
        key: u32,
        bytes: &[u8],
        initial: Option<Selection>,
        current: &AtomicU64,
        wake: &Wake,
    ) -> Result<Option<Resume>, String> {
        let row = self.info.game.request(key, bytes, initial, current, wake)?;
        if matches!(
            key,
            sdk::INAPI_HEALTH_SUBSCRIBE | sdk::INAPI_COMBAT_SUBSCRIBE
        ) || matches!(row, Some(Resume::Event(_)))
        {
            self.stream = None;
        }
        Ok(row)
    }
}
