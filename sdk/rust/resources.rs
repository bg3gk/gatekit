//! Subscribe to RESOURCES_CHANGED during initialization. Read initial values at READY.
//! During RESOURCE_PREPARE, resolved() returns the proposed values to this callback.
//! Validate and retain a private candidate, then acknowledge. Returning without an
//! acknowledgement rejects the group. Discard that candidate on RESOURCE_ABORT.
//! On RESOURCE_COMMIT publish the retained candidate and acknowledge the swap.
//! Old readers can retain immutable snapshots until they finish. Acknowledgement
//! confirms the consumer swap only. Engine effects have their own completion signals.

use super::*;

impl Client {
    /// Synchronous and single-use for the exact event and client. The ABI payload
    /// is the phase from Event.value encoded as one byte.
    pub fn acknowledge_resources(self, event: &Event) -> bool {
        if event.kind != RESOURCES_CHANGED
            || !matches!(event.value, RESOURCE_PREPARE | RESOURCE_COMMIT)
        {
            return false;
        }
        let phase = event.value as u8;
        unsafe { (self.0.write)(self.0.context, RESOURCE_ACK, event.generation, &phase, 1) == 0 }
    }
}
