use super::*;
use crate::inapi::{SUMMARY_VALUE, SummaryKey, Target};

impl Schema {
    /// A standalone event with the reserved summary routing key.
    pub fn is_summary(&self) -> bool {
        let fields = SummaryKey::LAYOUT.fields;
        self.phase == "event"
            && self.query.is_none()
            && self.request.len() == fields.len()
            && self.request.iter().zip(fields).all(|(a, b)| {
                a.name == b.name && a.scalar == b.scalar && a.count == b.count && a.array == b.array
            })
    }
}

impl<O: Record> Contract<SummaryKey, O> {
    fn publication(
        &self,
        target: Target,
        value: Result<O, Error>,
    ) -> Result<(SummaryKey, O), Error> {
        if O::LAYOUT.size > SUMMARY_VALUE {
            return Err(Error::Capacity);
        }
        if target.world == 0 || target.instance == 0 || target.uuid == [0; 16] {
            return Err(Error::Invalid);
        }
        let (status, value) = match value {
            Ok(v) => (0, v),
            Err(Error::Unavailable) => (
                Error::Unavailable as u8,
                O::decode(&[0; SUMMARY_VALUE][..O::LAYOUT.size]).ok_or(Error::Invalid)?,
            ),
            Err(_) => return Err(Error::Invalid),
        };
        Ok((
            SummaryKey {
                summary_world: target.world,
                uuid: target.uuid,
                instance: target.instance,
                status,
            },
            value,
        ))
    }

    /// Attach a new snapshot or explicit `Err(Error::Unavailable)` to a successful Wasm action.
    pub fn stage_summary(
        &self,
        target: Target,
        value: Result<O, Error>,
    ) -> Result<provider::Emission, Error> {
        let (key, fact) = self.publication(target, value)?;
        self.stage(key, fact)
    }

    /// Publish from the owning native action after registering with `publish_event`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn emit_summary(
        &self,
        client: Client,
        token: u64,
        target: Target,
        value: Result<O, Error>,
    ) -> Result<(), Error> {
        let (key, fact) = self.publication(target, value)?;
        self.emit(client, token, key, fact)
    }

    /// Decode a known section. A missing provider returns Unavailable unless
    /// discovery failed. An incompatible declaration returns Conflict.
    #[cfg(any(not(target_arch = "wasm32"), feature = "guest"))]
    pub fn read_summary(&self, summary: &crate::inapi::Summary) -> Result<O, Error> {
        let mut named = summary
            .sections
            .iter()
            .filter(|s| s.schema.operation == self.service.operation)
            .peekable();
        named
            .peek()
            .ok_or(summary.sections_error.unwrap_or(Error::Unavailable))?;
        let row = named
            .find(|s| s.schema.generation == self.service.generation)
            .ok_or(Error::Conflict)?;
        self.check_layout()?;
        if row.schema != self.schema() {
            return Err(Error::Conflict);
        }
        O::decode(row.value.as_deref().map_err(|e| *e)?).ok_or(Error::Internal)
    }
}

/// Declare a typed snapshot of mod state for the controlled character.
/// Register `SECTION` as an event. Publish at the source of a change and
/// republish after a world or character change. A summary never calls the mod.
///
/// ```
/// gatekit_sdk::summary_section! {
///     pub mod badges {
///         operation: "sample/guild/badges", generation: 1, policy: Fair,
///         description: "Number of badges held by this character.",
///         response Count { badges: u32 },
///     }
/// }
/// assert!(badges::SECTION.schema().is_summary());
/// ```
#[macro_export]
macro_rules! summary_section {
    ($vis:vis mod $module:ident {
        operation: $op:literal, generation: $generation:literal, policy: $policy:ident,
        description: $description:literal, response $output:ident $fields:tt $(,)?
    }) => {
        $vis mod $module {
            $crate::__gatekit_record!($output $fields);
            pub type __Input = $crate::inapi::SummaryKey;
            pub type __Output = $output;
            pub const KEY: &str = concat!($op, "\t", stringify!($generation));
            pub const SERVICE: $crate::services::Service = $crate::services::Service {
                operation: $op, generation: $generation, side: "client", phase: "event",
                description: $description,
                request: <__Input as $crate::services::Record>::LAYOUT,
                response: <$output as $crate::services::Record>::LAYOUT,
            };
            pub const SECTION: $crate::extensions::Contract<__Input, $output> =
                $crate::extension!(self, $policy, r#"{"summary_world":"1","uuid":[1,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0],"instance":"1","status":0}"#);
        }
    };
}
