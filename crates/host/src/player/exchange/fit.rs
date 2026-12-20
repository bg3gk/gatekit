//! Developer evidence for a returned Wasm batch. The SDK decodes these
//! responses and the provider decides which proposals to apply afterwards.
use super::Key;
use crate::contracts::Owner;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

// Eight maximum-length package IDs and digests fit in one inspector event.
const MAX_HANDLERS: usize = 8;

pub(super) struct Handlers {
    revision: u64,
    replies: Vec<Owner>,
    omitted: usize,
}

pub(in crate::player) struct FitBatch {
    handlers: Handlers,
    provider: Owner,
    key: Key,
    request: Vec<u8>,
    output: Vec<u8>,
    stride: usize,
}

impl Handlers {
    pub(super) fn new(revision: u64) -> Self {
        Self {
            revision,
            replies: Vec::new(),
            omitted: 0,
        }
    }

    pub(super) fn record(&mut self, package: &str, generation: u64) {
        if self.replies.len() < MAX_HANDLERS {
            self.replies.push(Owner {
                package: package.into(),
                generation,
            });
        } else {
            self.omitted += 1;
        }
    }

    pub(super) fn finish(
        self,
        revision: u64,
        provider: &str,
        generation: u64,
        key: Key,
        request: &[u8],
        output: Vec<u8>,
    ) -> Option<FitBatch> {
        // A handler fault can retire a generation during dispatch. Never
        // attribute surviving bytes to a different service snapshot.
        if self.revision != revision || self.replies.is_empty() {
            return None;
        }
        // The exchange has already checked both strides and request length.
        let stride = request.len() / key.request * key.response;
        if output.len() != stride * (self.replies.len() + self.omitted) {
            return None;
        }
        Some(FitBatch {
            handlers: self,
            provider: Owner {
                package: provider.into(),
                generation,
            },
            key,
            request: request.to_vec(),
            output,
            stride,
        })
    }
}

impl FitBatch {
    // Hash on the inspector thread. Keep private records out of the event log.
    pub(in crate::player) fn details(self) -> Value {
        let replies = self
            .handlers
            .replies
            .iter()
            .zip(self.output.chunks_exact(self.stride))
            .map(|(owner, bytes)| {
                json!({
                    "package":owner.package,
                    "generation":owner.generation,
                    "response_sha256":format!("{:x}", Sha256::digest(bytes)),
                })
            })
            .collect::<Vec<_>>();
        json!({
            "operation":self.key.op, "phase":self.key.phase,
            "provider":self.provider, "revision":self.handlers.revision,
            "records":self.request.len() / self.key.request,
            "request_sha256":format!("{:x}", Sha256::digest(&self.request)),
            "replies":replies, "omitted":self.handlers.omitted,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::Operation;

    fn key() -> Key {
        Key {
            op: Operation {
                operation: "test/gear/value.adjust".into(),
                generation: 2,
            },
            phase: "fit".into(),
            request: 2,
            response: 1,
        }
    }

    #[test]
    fn a_reply_identifies_one_handler_and_the_entire_request() {
        let mut handlers = Handlers::new(27);
        handlers.record("test/first", u64::MAX - 1);
        handlers.record("test/second", u64::MAX);
        let result = handlers
            .finish(27, "test/gear", 3, key(), b"abcabc", b"abcxyz".to_vec())
            .unwrap()
            .details();
        assert_eq!(
            result,
            json!({
                "operation":{"operation":"test/gear/value.adjust","generation":2},
                "phase":"fit","provider":{"package":"test/gear","generation":3},
                "revision":27,"records":3,"omitted":0,
                "request_sha256":"bbb59da3af939f7af5f360f2ceb80a496e3bae1cd87dde426db0ae40677e1c2c",
                "replies":[
                    {"package":"test/first","generation":u64::MAX - 1,
                     "response_sha256":"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"},
                    {"package":"test/second","generation":u64::MAX,
                     "response_sha256":"3608bca1e44ea6c4d268eb6db02260269892c0b42b86bbf1e77a6fa16c3c9282"}
                ]
            })
        );
    }

    #[test]
    fn retired_or_incomplete_batches_have_no_attribution() {
        for (revision, bytes) in [(4, 2), (3, 1), (3, 3)] {
            let mut handlers = Handlers::new(3);
            handlers.record("test/one", 5);
            assert!(
                handlers
                    .finish(revision, "test/gear", 2, key(), b"abcd", vec![0; bytes])
                    .is_none()
            );
        }
        assert!(
            Handlers::new(3)
                .finish(3, "test/gear", 2, key(), b"abcd", vec![])
                .is_none()
        );
    }

    #[test]
    fn omitted_handlers_are_counted_without_expanding_the_event() {
        use crate::research::inspector::{Inspector, Stamp};
        let provider = format!("test/{}", "x".repeat(123));
        let mut service = key();
        service.op.operation = format!("{provider}/{}", "a".repeat(127));
        let mut handlers = Handlers::new(u64::MAX);
        for i in 0..MAX_HANDLERS + 2 {
            handlers.record(&format!("test/{}{i}", "y".repeat(122)), u64::MAX);
        }
        let result = handlers
            .finish(
                u64::MAX,
                &provider,
                u64::MAX,
                service,
                b"ab",
                vec![0; MAX_HANDLERS + 2],
            )
            .unwrap()
            .details();
        assert_eq!(result["omitted"], 2);
        assert_eq!(result["replies"].as_array().unwrap().len(), MAX_HANDLERS);
        let mut inspector = Inspector::offline().unwrap();
        inspector.host(gatekit_sdk::WORLD_ENTER, 1, 1, Stamp::now());
        inspector.fit(1, result.clone(), Stamp::now());
        let report = inspector.command(json!({"op":"results"})).unwrap();
        let last = report["events"].as_array().unwrap().last().unwrap();
        assert_eq!(last["event"], "fit");
        assert_eq!(last["details"], result);
    }
}
