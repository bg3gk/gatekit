//! A panel submission belongs to one editor, Tools lease and world.
use serde_json::{Value, json};

pub(super) fn handles(source: &str) -> bool {
    matches!(
        source.split_whitespace().next(),
        Some(
            "rust"
                | "preview"
                | "scripts"
                | "open"
                | "save"
                | "run-file"
                | "preview-file"
                | "tools"
        )
    )
}

#[derive(Default)]
pub(super) struct Workbench {
    active: bool,
    watching: bool,
    last: Option<(u64, u64, u64)>,
    ticket: u64,
    pending: Option<Submission>,
}

struct Submission {
    editor: u64,
    epoch: u64,
    operation: String,
    source: Option<String>,
}

impl Workbench {
    pub fn disconnect(&mut self) -> Option<u64> {
        self.active = false;
        self.watching = false;
        self.last = None;
        self.pending.take().map(|p| p.editor)
    }

    pub fn submit(&mut self, editor: u64, epoch: u64, source: &str) -> Result<(), String> {
        let line = source.trim_start();
        let (operation, body) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let error = |message: &str| json!({"op":operation,"error":message}).to_string();
        if !self.active {
            return Err(error("Connect gatekit-dev to use the workbench"));
        }
        if self.pending.is_some() {
            return Err(error("A workbench request is pending"));
        }
        self.ticket = self
            .ticket
            .checked_add(1)
            .ok_or_else(|| error("Submission limit reached"))?;
        self.pending = Some(Submission {
            editor,
            epoch,
            operation: operation.into(),
            source: Some(body.into()),
        });
        Ok(())
    }

    pub fn ready(&mut self, revision: (u64, u64, u64)) -> bool {
        let changed = self.last.replace(revision) != Some(revision);
        (self.watching && changed) || self.pending.as_ref().is_some_and(|p| p.source.is_some())
    }

    pub fn command(
        &mut self,
        request: &Value,
        epoch: u64,
        reply: impl FnOnce(u64, String),
    ) -> Result<Value, String> {
        match request["op"].as_str() {
            Some("workbench") => {
                self.watching = request["watch"]
                    .as_bool()
                    .ok_or("Missing subscription state")?;
                self.active = true;
                self.last = None;
                Ok(Value::Null)
            }
            Some("submission") if self.active => {
                if let Some(pending) = &mut self.pending {
                    if pending.epoch != epoch {
                        reply(
                            pending.editor,
                            json!({"op":pending.operation,"error":"World changed before submission"}).to_string(),
                        );
                        self.pending = None;
                    } else if let Some(body) = pending.source.take() {
                        return Ok(
                            json!({"ticket":self.ticket,"op":pending.operation,"source":body,"epoch":epoch}),
                        );
                    }
                }
                Ok(Value::Null)
            }
            Some("answer") if self.active && request["ticket"] == self.ticket => {
                let result = request["text"].as_str().ok_or("Missing console answer")?;
                let pending = self
                    .pending
                    .as_ref()
                    .filter(|p| p.source.is_none())
                    .ok_or("No dispatched submission")?;
                let message = if pending.epoch == epoch {
                    result.to_owned()
                } else {
                    json!({"op":pending.operation,"error":"World changed during evaluation"})
                        .to_string()
                };
                reply(pending.editor, message);
                self.pending = None;
                Ok(Value::Null)
            }
            _ => Err("Expired workbench request".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_file_keeps_the_operation_and_digest_across_dispatch() {
        let mut workbench = Workbench::default();
        let reference = format!("kit/status.rs {}", "b".repeat(64));
        let command = format!("preview-file {reference}");
        assert!(handles(&command));
        let denied = workbench.submit(4, 9, &command).unwrap_err();
        let check_error = |editor, text: String| {
            assert_eq!(editor, 4);
            let reply: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(reply["op"], "preview-file");
            assert!(reply["error"].is_string());
            assert!(reply.get("value").is_none());
        };
        check_error(4, denied);
        let unexpected = |_, _| panic!("unexpected reply");
        let connect = json!({"op":"workbench","watch":false});
        let fetch = json!({"op":"submission"});
        workbench.command(&connect, 9, unexpected).unwrap();
        workbench.submit(4, 9, &command).unwrap();
        assert!(
            workbench
                .command(&fetch, 10, check_error)
                .unwrap()
                .is_null()
        );
        workbench.submit(4, 10, &command).unwrap();
        let ticket = workbench.command(&fetch, 10, unexpected).unwrap();
        assert_eq!(ticket["op"], "preview-file");
        assert_eq!(ticket["source"], reference);
        assert_eq!(ticket["epoch"], 10);
        let answer = json!({"op":"answer","ticket":ticket["ticket"],
            "text":json!({"op":"preview-file","value":10}).to_string()});
        workbench.command(&answer, 11, check_error).unwrap();
    }

    #[test]
    fn delivery_is_single_use_and_bound_to_the_editor_and_world() {
        let mut w = Workbench::default();
        let connect = json!({"op":"workbench","watch":true});
        let fetch = json!({"op":"submission"});
        let unexpected = |_, _| panic!("unexpected reply");
        assert!(w.submit(2, 3, "rust obs").is_err());
        w.command(&connect, 3, unexpected).unwrap();
        assert!(w.ready((3, 2, 0)));
        assert!(!w.ready((3, 2, 0)));
        assert!(w.ready((3, 2, 1)));
        w.submit(2, 3, "rust obs").unwrap();
        assert!(w.ready((3, 2, 1)));
        let job = w.command(&fetch, 3, unexpected).unwrap();
        assert_eq!(job["op"], "rust");
        assert_eq!(job["source"], "obs");
        assert!(w.command(&fetch, 3, unexpected).unwrap().is_null());
        let answer = json!({"op":"answer","ticket":job["ticket"],"text":"result"});
        w.command(&answer, 4, |editor, text| {
            assert_eq!(editor, 2);
            assert!(text.contains("World changed"));
        })
        .unwrap();
        assert!(w.command(&answer, 4, unexpected).is_err());
        w.submit(9, 4, "42").unwrap();
        assert_eq!(w.disconnect(), Some(9));
        w.command(&connect, 4, unexpected).unwrap();
        assert!(w.command(&fetch, 4, unexpected).unwrap().is_null());
        w.submit(10, 4, "9").unwrap();
        w.command(&fetch, 4, unexpected).unwrap();
        assert!(w.command(&answer, 4, unexpected).is_err());
    }
}
