//! In-process research primitives for callbacks with an already qualified binding.
pub mod inspector;
use std::{
    collections::VecDeque,
    num::{NonZeroU32, NonZeroU64},
    time::{Duration, Instant},
};

const MAX_BYTES: usize = 4096;
/// Maximum number of events retained for an inspector window.
pub const MAX_EVENTS: usize = 128;
const MAX_WINDOW: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    pub card: String,
    pub image_sha256: [u8; 32],
    pub module_sha256: [u8; 32],
    pub pid: NonZeroU32,
    pub process_creation: NonZeroU64,
    pub object_generation: NonZeroU64,
    pub offset: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    InvalidRange,
    DifferentBinding,
    Busy,
    Unavailable,
    InvalidDuration,
    Exhausted,
    UnknownCompletion,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reading {
    pub revision: NonZeroU64,
    pub bytes: Box<[u8]>,
}

/// The provider acquires these observations in the owning game phase.
/// It advances revision on every write, even when the bytes do not change.
pub trait Field {
    fn binding(&self) -> Binding;
    fn read(&self) -> Result<Reading, Error>;
    /// Returns bytes for a qualified executable module range, if available.
    fn code(
        &self,
        _binding: &Binding,
        _module_rva: u32,
        _length: usize,
    ) -> Result<Box<[u8]>, Error> {
        Err(Error::Unavailable)
    }
    /// Compares binding, revision and baseline and writes atomically.
    /// A provider must decline stale, unauthorised or unavailable fields.
    fn compare_write(
        &mut self,
        binding: &Binding,
        expected: &Reading,
        bytes: &[u8],
    ) -> Result<Reading, Error>;
}

/// A developer request describes one command. The owning runtime resolves the
/// snapshot handle and dispatches the command in the provider's game phase.
#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Snapshot,
    Observation,
    Code {
        module_rva: Option<u32>,
        length: usize,
    },
    Decompile {
        module_rva: Option<u32>,
        length: usize,
    },
    Begin(Duration),
    End(NonZeroU64),
    Write {
        snapshot: NonZeroU64,
        bytes: Box<[u8]>,
    },
    Release(NonZeroU64),
}

/// Parse a sampled frame's module SHA-256 and RVA. The caller must pin
/// the returned image digest to its provider before making any observation.
pub fn frame_card(card: &str) -> Option<(&str, u32)> {
    let (digest, hex) = card.strip_prefix("sampled-frame.")?.split_once('.')?;
    let canonical_hex = |text: &str| {
        text.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    if digest.len() != 64 || hex.len() != 8 || !canonical_hex(digest) || !canonical_hex(hex) {
        return None;
    }
    Some((digest, u32::from_str_radix(hex, 16).ok()?))
}

pub fn selected_rva(card: &str, explicit: Option<u32>) -> Option<u32> {
    let (_, selected) = frame_card(card)?;
    explicit
        .is_none_or(|supplied| supplied == selected)
        .then_some(selected)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordOutcome {
    Success,
    Unavailable,
    Timeout,
    Error,
}

impl RecordOutcome {
    pub fn from_error(error: &(dyn std::error::Error + 'static)) -> Self {
        match error
            .downcast_ref::<std::io::Error>()
            .map(std::io::Error::kind)
        {
            Some(std::io::ErrorKind::TimedOut) => Self::Timeout,
            Some(
                std::io::ErrorKind::Unsupported
                | std::io::ErrorKind::NotConnected
                | std::io::ErrorKind::ConnectionRefused,
            ) => Self::Unavailable,
            _ => Self::Error,
        }
    }
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Unavailable => "unavailable",
            Self::Timeout => "timeout",
            Self::Error => "error",
        }
    }
}

pub fn parse_command(source: &str) -> Result<Command, String> {
    if source.len() > 8192 {
        return Err("Research command exceeds source limit".into());
    }
    let command = source.trim_end_matches(['\r', '\n']);
    if command.chars().any(char::is_control) {
        return Err("Expected one research command".into());
    }
    fn id(value: &str) -> Result<NonZeroU64, String> {
        if !value.bytes().all(|b| b.is_ascii_digit()) {
            return Err("Expected an unsigned decimal identifier".into());
        }
        value
            .parse()
            .map_err(|_| "Invalid research command identifier".into())
    }
    match command.split(' ').collect::<Vec<_>>().as_slice() {
        ["snapshot"] => Ok(Command::Snapshot),
        ["observation"] => Ok(Command::Observation),
        [action @ ("code" | "decompile"), rva, length] => {
            let module_rva = Some(
                match rva.strip_prefix("0x") {
                    Some(hex) => u32::from_str_radix(hex, 16),
                    None => rva.parse(),
                }
                .map_err(|_| "Invalid code RVA")?,
            );
            let length = length.parse().map_err(|_| "Invalid code range length")?;
            Ok(if *action == "code" {
                Command::Code { module_rva, length }
            } else {
                Command::Decompile { module_rva, length }
            })
        }
        [action @ ("code" | "decompile"), length] => {
            let length = length.parse().map_err(|_| "Invalid code range length")?;
            Ok(if *action == "code" {
                Command::Code {
                    module_rva: None,
                    length,
                }
            } else {
                Command::Decompile {
                    module_rva: None,
                    length,
                }
            })
        }
        ["begin", ms] if ms.parse::<u64>().is_ok_and(|ms| (1..=10_000).contains(&ms)) => {
            Ok(Command::Begin(Duration::from_millis(id(ms)?.get())))
        }
        ["end", ticket] => Ok(Command::End(id(ticket)?)),
        ["release", ticket] => Ok(Command::Release(id(ticket)?)),
        ["write", snapshot, hex]
            if !hex.is_empty()
                && hex.len() <= MAX_BYTES * 2
                && hex.len() % 2 == 0
                && hex.bytes().all(|byte| byte.is_ascii_hexdigit()) =>
        {
            let bytes = (0..hex.len())
                .step_by(2)
                .map(|offset| u8::from_str_radix(&hex[offset..offset + 2], 16))
                .collect::<Result<Box<[_]>, _>>()
                .map_err(|_| "Invalid research byte string")?;
            Ok(Command::Write {
                snapshot: id(snapshot)?,
                bytes,
            })
        }
        _ => Err("Invalid research command".into()),
    }
}

struct Lease {
    ticket: NonZeroU64,
    baseline: Reading,
    applied: Reading,
}

pub enum Reply {
    Snapshot {
        handle: NonZeroU64,
        snapshot: Snapshot,
    },
    Code(Code),
    Begun(NonZeroU64),
    Ended(Report),
    Written(NonZeroU64),
    Released(bool),
}

pub struct Code {
    pub binding: Binding,
    pub module_rva: u32,
    pub bytes: Box<[u8]>,
}

/// One field in one exact object lifetime. The application retains
/// this value across commands and supplies callbacks in the provider's phase.
pub struct Session<P> {
    provider: P,
    binding: Binding,
    recorder: Recorder,
    last_ticket: u64,
    lease: Option<Lease>,
    command_snapshot: Option<(NonZeroU64, Snapshot)>,
    last_snapshot: u64,
    mutation_unknown: bool,
}

impl<P: Field> Session<P> {
    pub fn open(provider: P) -> Self {
        let binding = provider.binding();
        Self {
            provider,
            binding,
            recorder: Recorder::default(),
            last_ticket: 0,
            lease: None,
            command_snapshot: None,
            last_snapshot: 0,
            mutation_unknown: false,
        }
    }

    pub fn dispatch(&mut self, command: Command) -> Result<Reply, Error> {
        Ok(match command {
            Command::Observation | Command::Decompile { .. } => return Err(Error::Unavailable),
            Command::Snapshot => {
                let snapshot = self.snapshot()?;
                let handle = self
                    .last_snapshot
                    .checked_add(1)
                    .and_then(NonZeroU64::new)
                    .ok_or(Error::Exhausted)?;
                self.last_snapshot = handle.get();
                self.command_snapshot = Some((handle, snapshot.clone()));
                Reply::Snapshot { handle, snapshot }
            }
            Command::Code { module_rva, length } => {
                let selected = module_rva
                    .or_else(|| {
                        let (digest, rva) = frame_card(&self.binding.card)?;
                        let pinned: String = self
                            .binding
                            .image_sha256
                            .iter()
                            .map(|byte| format!("{byte:02x}"))
                            .collect();
                        (digest == pinned).then_some(rva)
                    })
                    .ok_or(Error::Unavailable)?;
                Reply::Code(self.code(selected, length)?)
            }
            Command::Begin(duration) => Reply::Begun(self.begin(duration)?),
            Command::End(ticket) => Reply::Ended(self.end(ticket)?),
            Command::Write { snapshot, bytes } => {
                let (handle, expected) =
                    self.command_snapshot.as_ref().ok_or(Error::Unavailable)?;
                if *handle != snapshot {
                    return Err(Error::Unavailable);
                }
                let expected = expected.clone();
                Reply::Written(self.write(&expected, &bytes)?)
            }
            Command::Release(ticket) => Reply::Released(self.release(ticket)?),
        })
    }

    fn read(&self) -> Result<Reading, Error> {
        if self.provider.binding() != self.binding {
            return Err(Error::DifferentBinding);
        }
        self.provider.read()
    }

    pub fn snapshot(&self) -> Result<Snapshot, Error> {
        let reading = self.read()?;
        let mut snapshot = Snapshot::capture(self.binding.clone(), &reading.bytes)?;
        snapshot.revision = Some(reading.revision);
        Ok(snapshot)
    }

    pub fn code(&self, module_rva: u32, length: usize) -> Result<Code, Error> {
        if !(1..=MAX_BYTES).contains(&length) || module_rva.checked_add(length as u32).is_none() {
            return Err(Error::InvalidRange);
        }
        if self.provider.binding() != self.binding {
            return Err(Error::DifferentBinding);
        }
        let bytes = self.provider.code(&self.binding, module_rva, length)?;
        if bytes.len() != length {
            return Err(Error::Unavailable);
        }
        Ok(Code {
            binding: self.binding.clone(),
            module_rva,
            bytes,
        })
    }

    pub fn begin(&mut self, duration: Duration) -> Result<NonZeroU64, Error> {
        self.read()?;
        self.recorder.begin(self.binding.clone(), duration)
    }

    pub fn end(&mut self, ticket: NonZeroU64) -> Result<Report, Error> {
        self.recorder.end(ticket)
    }

    pub fn record(
        &mut self,
        binding: &Binding,
        thread: u32,
        pc: u32,
        target: Option<u32>,
        access: Access,
    ) {
        self.recorder.record(binding, thread, pc, target, access);
    }

    /// Apply a compare-and-write to the exact snapshot returned by this session.
    pub fn write(&mut self, expected: &Snapshot, bytes: &[u8]) -> Result<NonZeroU64, Error> {
        if self.mutation_unknown {
            return Err(Error::UnknownCompletion);
        }
        if self.lease.is_some() {
            return Err(Error::Busy);
        }
        if expected.binding != self.binding {
            return Err(Error::DifferentBinding);
        }
        if bytes.len() != expected.bytes.len() {
            return Err(Error::InvalidRange);
        }
        let baseline = self.read()?;
        if baseline.bytes != expected.bytes || expected.revision != Some(baseline.revision) {
            return Err(Error::Unavailable);
        }
        let ticket = self
            .last_ticket
            .checked_add(1)
            .and_then(NonZeroU64::new)
            .ok_or(Error::Exhausted)?;
        let applied = self
            .provider
            .compare_write(&self.binding, &baseline, bytes)
            .inspect_err(|error| self.mutation_unknown = *error == Error::UnknownCompletion)?;
        if applied.bytes.as_ref() != bytes || applied.revision <= baseline.revision {
            self.mutation_unknown = true;
            return Err(Error::UnknownCompletion);
        }
        self.last_ticket = ticket.get();
        self.lease = Some(Lease {
            ticket,
            baseline,
            applied,
        });
        Ok(ticket)
    }

    /// Release a lease. False means a newer writer or object replaced it.
    pub fn release(&mut self, ticket: NonZeroU64) -> Result<bool, Error> {
        if self.mutation_unknown {
            return Err(Error::UnknownCompletion);
        }
        let lease = self
            .lease
            .as_ref()
            .filter(|lease| lease.ticket == ticket)
            .ok_or(Error::Unavailable)?;
        if self.provider.binding() != self.binding || self.read()? != lease.applied {
            self.lease = None;
            return Ok(false);
        }
        let result = self
            .provider
            .compare_write(&self.binding, &lease.applied, &lease.baseline.bytes)
            .inspect_err(|error| self.mutation_unknown = *error == Error::UnknownCompletion)?;
        if result.bytes != lease.baseline.bytes || result.revision <= lease.applied.revision {
            self.mutation_unknown = true;
            return Err(Error::UnknownCompletion);
        }
        self.lease = None;
        Ok(true)
    }
}

#[derive(Clone)]
pub struct Snapshot {
    binding: Binding,
    bytes: Box<[u8]>,
    revision: Option<NonZeroU64>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Change<'a> {
    pub offset: u32,
    pub before: &'a [u8],
    pub after: &'a [u8],
}

impl Snapshot {
    /// Copies bytes supplied by the provider while its binding is valid.
    pub fn capture(binding: Binding, bytes: &[u8]) -> Result<Self, Error> {
        if bytes.is_empty()
            || bytes.len() > MAX_BYTES
            || binding.offset.checked_add(bytes.len() as u32).is_none()
        {
            return Err(Error::InvalidRange);
        }
        Ok(Self {
            binding,
            bytes: bytes.into(),
            revision: None,
        })
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
    pub fn binding(&self) -> &Binding {
        &self.binding
    }

    pub fn diff<'a>(&'a self, after: &'a Self) -> Result<Vec<Change<'a>>, Error> {
        if self.binding != after.binding || self.bytes.len() != after.bytes.len() {
            return Err(Error::DifferentBinding);
        }
        let mut changes = Vec::new();
        let mut differences = self.bytes.iter().zip(&after.bytes).enumerate().peekable();
        while let Some((first, (before, after_byte))) = differences.next() {
            if before == after_byte {
                continue;
            }
            let mut last = first + 1;
            while differences.next_if(|(_, (a, b))| a != b).is_some() {
                last += 1;
            }
            changes.push(Change {
                offset: self.binding.offset + first as u32,
                before: &self.bytes[first..last],
                after: &after.bytes[first..last],
            });
        }
        Ok(changes)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Execute,
    Read,
    Write,
}

#[derive(Debug)]
pub struct Event {
    pub elapsed: Duration,
    pub thread: u32,
    pub instruction_rva: u32,
    pub target_offset: Option<u32>,
    pub access: Access,
}

#[derive(Debug)]
pub struct Report {
    pub binding: Binding,
    pub expired: bool,
    pub dropped: u64,
    pub events: VecDeque<Event>,
}

struct Window {
    ticket: NonZeroU64,
    start: Instant,
    deadline: Instant,
    report: Report,
}

/// A callback recorder bound to one runtime instance and accessed on its owning phase.
/// It reports submitted observations; callback coverage belongs to the provider.
#[derive(Default)]
pub struct Recorder {
    sequence: u64,
    active: Option<Window>,
    expired: Option<(NonZeroU64, Report)>,
}

impl Recorder {
    fn expire(&mut self, now: Instant) {
        if self
            .active
            .as_ref()
            .is_some_and(|window| now >= window.deadline)
            && let Some(mut window) = self.active.take()
        {
            window.report.expired = true;
            self.expired = Some((window.ticket, window.report));
        }
    }

    pub fn begin(&mut self, binding: Binding, duration: Duration) -> Result<NonZeroU64, Error> {
        let start = Instant::now();
        self.expire(start);
        if self.active.is_some() {
            return Err(Error::Busy);
        }
        if duration.is_zero() || duration > MAX_WINDOW {
            return Err(Error::InvalidDuration);
        }
        let ticket = self
            .sequence
            .checked_add(1)
            .and_then(NonZeroU64::new)
            .ok_or(Error::Exhausted)?;
        self.sequence = ticket.get();
        self.active = Some(Window {
            ticket,
            start,
            deadline: start + duration,
            report: Report {
                binding,
                expired: false,
                dropped: 0,
                events: VecDeque::with_capacity(MAX_EVENTS),
            },
        });
        Ok(ticket)
    }

    pub fn record(
        &mut self,
        binding: &Binding,
        thread: u32,
        instruction_rva: u32,
        target_offset: Option<u32>,
        access: Access,
    ) {
        let now = Instant::now();
        self.expire(now);
        let Some(window) = self.active.as_mut() else {
            return;
        };
        if &window.report.binding != binding {
            return;
        }
        if window.report.events.len() == MAX_EVENTS {
            window.report.events.pop_front();
            window.report.dropped = window.report.dropped.saturating_add(1);
        }
        window.report.events.push_back(Event {
            elapsed: now - window.start,
            thread,
            instruction_rva,
            target_offset,
            access,
        });
    }

    pub fn end(&mut self, ticket: NonZeroU64) -> Result<Report, Error> {
        self.expire(Instant::now());
        if self
            .active
            .as_ref()
            .is_some_and(|window| window.ticket == ticket)
        {
            return self
                .active
                .take()
                .map(|window| window.report)
                .ok_or(Error::Unavailable);
        }
        if self
            .expired
            .as_ref()
            .is_some_and(|(owner, _)| *owner == ticket)
        {
            return self
                .expired
                .take()
                .map(|(_, report)| report)
                .ok_or(Error::Unavailable);
        }
        Err(Error::Unavailable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn research_ids_do_not_round_through_double() {
        for id in [1u64 << 53, (1u64 << 53) + 1, u64::MAX] {
            let source = format!("end {id}");
            assert!(matches!(parse_command(&source), Ok(Command::End(n)) if n.get() == id));
        }
        for bad in [
            "end 0",
            "end 1.5",
            "end +1",
            "end 18446744073709551616",
            "end 2\nsnapshot",
            "code 1 2 3",
            "begin 10001",
            "write 4 xx",
        ] {
            assert!(parse_command(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn can_select_canonical_card_without_retyping_its_rva() {
        let card = format!("sampled-frame.{}.04e7b670", "a".repeat(64));
        assert_eq!(
            parse_command("code 16"),
            Ok(Command::Code {
                module_rva: None,
                length: 16
            })
        );
        assert_eq!(
            parse_command("decompile 0x4e7b670 278"),
            Ok(Command::Decompile {
                module_rva: Some(0x4e7b670),
                length: 278
            })
        );
        assert_eq!(selected_rva(&card, None), Some(0x4e7b670));
        assert_eq!(selected_rva(&card, Some(0x4e7b671)), None);
        assert_eq!(selected_rva(&card.to_uppercase(), None), None);
        assert_eq!(
            RecordOutcome::from_error(&std::io::Error::from(std::io::ErrorKind::TimedOut)).as_str(),
            "timeout"
        );
        assert_eq!(
            RecordOutcome::from_error(&std::io::Error::from(std::io::ErrorKind::Unsupported))
                .as_str(),
            "unavailable"
        );
    }

    fn binding() -> Binding {
        Binding {
            card: "stock/object-name".into(),
            image_sha256: [7; 32],
            module_sha256: [8; 32],
            pid: NonZeroU32::MIN,
            process_creation: NonZeroU64::MIN,
            object_generation: NonZeroU64::MIN,
            offset: 4,
        }
    }

    struct Fixture(Reading);

    impl Field for Fixture {
        fn binding(&self) -> Binding {
            binding()
        }
        fn read(&self) -> Result<Reading, Error> {
            Ok(self.0.clone())
        }
        fn code(&self, requested: &Binding, rva: u32, length: usize) -> Result<Box<[u8]>, Error> {
            if requested != &binding() || (rva, length) != (50, 2) {
                return Err(Error::Unavailable);
            }
            Ok(Box::new([0x90, 0xc3]))
        }
        fn compare_write(
            &mut self,
            requested: &Binding,
            expected: &Reading,
            bytes: &[u8],
        ) -> Result<Reading, Error> {
            if requested != &binding() || expected != &self.0 {
                return Err(Error::Unavailable);
            }
            self.0 = Reading {
                revision: self.0.revision.checked_add(1).ok_or(Error::Exhausted)?,
                bytes: bytes.into(),
            };
            self.read()
        }
    }

    #[test]
    fn typed_commands_drive_one_fixture_session() {
        let mut session = Session::open(Fixture(Reading {
            revision: NonZeroU64::MIN,
            bytes: Box::new([1]),
        }));
        let run = |session: &mut Session<Fixture>, source| {
            session
                .dispatch(parse_command(source).unwrap())
                .ok()
                .unwrap()
        };
        let Reply::Code(code) = run(&mut session, "code 50 2") else {
            panic!()
        };
        assert_eq!(code.bytes.as_ref(), &[0x90, 0xc3]);
        assert_eq!(code.binding, binding());
        assert!(matches!(
            session.code(u32::MAX, 1),
            Err(Error::InvalidRange)
        ));
        let Reply::Snapshot {
            snapshot: before, ..
        } = run(&mut session, "snapshot")
        else {
            panic!()
        };
        let Reply::Begun(_) = run(&mut session, "begin 1000") else {
            panic!()
        };
        let Reply::Written(_) = run(&mut session, "write 1 02") else {
            panic!()
        };
        session.record(&binding(), 1, 50, Some(4), Access::Write);
        let Reply::Ended(trace) = run(&mut session, "end 1") else {
            panic!()
        };
        assert_eq!(trace.events.len(), 1);
        let Reply::Snapshot {
            snapshot: after, ..
        } = run(&mut session, "snapshot")
        else {
            panic!()
        };
        assert_eq!(
            before.diff(&after).unwrap(),
            [Change {
                offset: 4,
                before: &[1],
                after: &[2]
            }]
        );
        assert!(matches!(
            run(&mut session, "release 1"),
            Reply::Released(true)
        ));
        assert_eq!(session.snapshot().unwrap().bytes(), &[1]);
        assert!(matches!(
            session.dispatch(parse_command("write 2 03").unwrap()),
            Err(Error::Unavailable)
        ));
    }

    #[test]
    fn equal_value_new_writer_supersedes_lease() {
        let mut session = Session::open(Fixture(Reading {
            revision: NonZeroU64::MIN,
            bytes: Box::new([1]),
        }));
        let ticket = session.write(&session.snapshot().unwrap(), &[2]).unwrap();
        let independent = session.provider.read().unwrap();
        session
            .provider
            .compare_write(&binding(), &independent, &[2])
            .unwrap();
        assert_eq!(session.release(ticket), Ok(false));
        assert_eq!(session.snapshot().unwrap().bytes(), &[2]);
    }

    #[test]
    fn snapshots_reject_replaced_objects_and_keep_contiguous_differences() {
        let before = Snapshot::capture(binding(), &[0; 4]).unwrap();
        let after = Snapshot::capture(binding(), &[1, 2, 0, 3]).unwrap();
        assert_eq!(
            before.diff(&after).unwrap(),
            [
                Change {
                    offset: 4,
                    before: &[0, 0],
                    after: &[1, 2]
                },
                Change {
                    offset: 7,
                    before: &[0],
                    after: &[3]
                },
            ]
        );
        let mut replaced = binding();
        replaced.object_generation = NonZeroU64::new(2).unwrap();
        assert_eq!(
            before.diff(&Snapshot::capture(replaced, &[0; 4]).unwrap()),
            Err(Error::DifferentBinding)
        );
    }

    #[test]
    fn window_preserves_ticket_and_reports_retention_loss() {
        let mut recorder = Recorder::default();
        let binding = binding();
        let ticket = recorder
            .begin(binding.clone(), Duration::from_secs(2))
            .unwrap();
        assert!(matches!(
            recorder.end(NonZeroU64::new(2).unwrap()),
            Err(Error::Unavailable)
        ));
        for rva in 0..=MAX_EVENTS as u32 {
            recorder.record(&binding, 1, rva, Some(4), Access::Write);
        }
        let report = recorder.end(ticket).unwrap();
        assert_eq!(report.events.len(), MAX_EVENTS);
        assert_eq!(report.events.front().unwrap().instruction_rva, 1);
        assert_eq!(report.dropped, 1);
        assert!(!report.expired);
    }

    #[test]
    fn expired_window_can_be_retrieved_while_the_next_window_is_active() {
        let mut recorder = Recorder::default();
        let old = recorder.begin(binding(), Duration::from_secs(2)).unwrap();
        recorder.active.as_mut().unwrap().deadline = Instant::now();
        let next = recorder.begin(binding(), Duration::from_secs(2)).unwrap();
        assert!(recorder.end(old).unwrap().expired);
        assert!(!recorder.end(next).unwrap().expired);
    }
}
