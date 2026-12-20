//! The only mutable addressable object in the developer endpoint.
use std::collections::VecDeque;

const CAPACITY: usize = 16;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CellRequest {
    Inspect,
    Acquire {
        expected: u64,
        generation: u64,
        value: u64,
    },
    Replace {
        expected: u64,
        generation: u64,
        value: u64,
    },
    Release {
        lease: u64,
    },
    Watch {
        after: u64,
    },
}

impl CellRequest {
    pub(crate) fn parse<'a>(mut args: impl Iterator<Item = &'a str>) -> Option<Self> {
        let op = args.next()?;
        let request = match op {
            "inspect" => Self::Inspect,
            "acquire" | "replace" => {
                let expected = args.next()?.parse().ok()?;
                let generation = args.next()?.parse().ok()?;
                let value = args.next()?.parse().ok()?;
                if op == "acquire" {
                    Self::Acquire {
                        expected,
                        generation,
                        value,
                    }
                } else {
                    Self::Replace {
                        expected,
                        generation,
                        value,
                    }
                }
            }
            "release" => Self::Release {
                lease: args.next()?.parse().ok()?,
            },
            "watch" => Self::Watch {
                after: args.next()?.parse().ok()?,
            },
            _ => return None,
        };
        args.next().is_none().then_some(request)
    }

    pub(crate) fn wire(self) -> String {
        match self {
            Self::Inspect => "inspect".into(),
            Self::Acquire {
                expected,
                generation,
                value,
            } => format!("acquire {expected} {generation} {value}"),
            Self::Replace {
                expected,
                generation,
                value,
            } => format!("replace {expected} {generation} {value}"),
            Self::Release { lease } => format!("release {lease}"),
            Self::Watch { after } => format!("watch {after}"),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Inspect => "inspect",
            Self::Acquire { .. } => "acquire",
            Self::Replace { .. } => "replace",
            Self::Release { .. } => "release",
            Self::Watch { .. } => "watch",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        self.name()
    }
}

#[derive(Default)]
pub(crate) struct Cell {
    value: u64,
    generation: u64,
    lease: Option<(u64, u64)>,
    sequence: u64,
    events: VecDeque<String>,
}

impl Cell {
    pub(crate) fn execute(&mut self, request: CellRequest, creation: u64) -> String {
        let name = request.name();
        let outcome = match request {
            CellRequest::Inspect | CellRequest::Watch { .. } => "observed",
            CellRequest::Acquire {
                expected,
                generation,
                value,
            }
            | CellRequest::Replace {
                expected,
                generation,
                value,
            } => {
                if (self.value, self.generation) != (expected, generation) {
                    "conflict"
                } else if matches!(request, CellRequest::Acquire { .. }) && self.lease.is_some() {
                    "busy"
                } else if let Some(next) = self.generation.checked_add(1) {
                    self.lease = matches!(request, CellRequest::Acquire { .. })
                        .then_some((next, self.value));
                    self.generation = next;
                    self.value = value;
                    "applied"
                } else {
                    "exhausted"
                }
            }
            CellRequest::Release { lease } => {
                if let Some((token, baseline)) = self
                    .lease
                    .filter(|(token, _)| *token == lease && *token == self.generation)
                {
                    if let Some(next) = token.checked_add(1) {
                        self.lease = None;
                        self.generation = next;
                        self.value = baseline;
                        "restored"
                    } else {
                        "exhausted"
                    }
                } else {
                    "superseded"
                }
            }
        };
        let (lost, events) = if let CellRequest::Watch { after } = request {
            let dropped = self.sequence.saturating_sub(self.events.len() as u64);
            let events = self
                .events
                .iter()
                .skip(after.saturating_sub(dropped).min(CAPACITY as u64) as usize)
                .cloned()
                .collect::<Vec<_>>()
                .join(",");
            (dropped.saturating_sub(after), events)
        } else {
            // The endpoint admits only a bounded number of new request IDs per lifetime.
            self.sequence += 1;
            if self.events.len() == CAPACITY {
                self.events.pop_front();
            }
            self.events.push_back(format!(
                "{}:{name}:{outcome}:{}:{}",
                self.sequence, self.value, self.generation
            ));
            (0, String::new())
        };
        let lease = self.lease.map_or(0, |(token, _)| token);
        format!(
            "executed=cell\nscope=gatekit-owned-fixture\noperation={name}\nprocess_creation_filetime={creation}\nobserved={outcome}\nvalue={}\ngeneration={}\nlease={lease}\nsequence={}\nlost={lost}\nevents={events}\n",
            self.value, self.generation, self.sequence
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lease_release_is_conditional_and_history_reports_loss() {
        let mut cell = Cell::default();
        let mut apply = |command| cell.execute(command, 7);
        assert!(
            apply(CellRequest::Acquire {
                expected: 0,
                generation: 0,
                value: 4
            })
            .contains("lease=1")
        );
        assert!(
            apply(CellRequest::Replace {
                expected: 4,
                generation: 0,
                value: 8
            })
            .contains("observed=conflict")
        );
        assert!(
            apply(CellRequest::Release { lease: 1 })
                .contains("observed=restored\nvalue=0\ngeneration=2")
        );
        assert!(
            apply(CellRequest::Acquire {
                expected: 0,
                generation: 2,
                value: 4
            })
            .contains("lease=3")
        );
        assert!(
            apply(CellRequest::Replace {
                expected: 4,
                generation: 3,
                value: 4
            })
            .contains("generation=4")
        );
        assert!(
            apply(CellRequest::Release { lease: 3 })
                .contains("observed=superseded\nvalue=4\ngeneration=4")
        );
        for _ in 0..CAPACITY {
            apply(CellRequest::Inspect);
        }
        let watch = apply(CellRequest::Watch { after: 0 });
        assert!(watch.contains("lost=6\n"));
        assert!(watch.contains("events=7:inspect:observed:4:4"));
        assert!(apply(CellRequest::Watch { after: 22 }).contains("lost=0\nevents=\n"));
    }
}
