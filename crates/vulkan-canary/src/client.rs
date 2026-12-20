pub use crate::cell::CellRequest;
use std::{
    collections::BTreeMap,
    env,
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    path::Path,
    time::{Duration, Instant},
};

const STOCK: &str = include_str!("../../game/fixtures/stock-bin-25605617.sha256");
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub enum Request {
    Status,
    Present,
    TracePresent,
    TracePresentBegin { duration_ms: u64 },
    TracePresentEnd { ticket: u128 },
    ReadImage { rva: u32, length: u32 },
    Cell(CellRequest),
}

pub enum Response {
    Status,
    Present(Capture),
    TracePresent(Trace),
    TracePresentBegun {
        ticket: u128,
        start_unix_ns: u128,
        max_window: Duration,
    },
    TracePresentEnded {
        ticket: u128,
        completion: TraceCompletion,
        trace: Trace,
    },
    Image {
        rva: u32,
        bytes: Vec<u8>,
    },
    Cell(CellObservation),
    Unavailable(Unavailable),
}

pub enum Unavailable {
    PresentTimeout,
    TraceWindow,
    TraceBusy,
    TraceTicket,
    ImageRange,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TraceCompletion {
    Ended,
    Expired,
}

fn parse_trace_ticket(value: &str) -> Result<u128> {
    if value.len() != 32
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(
            "Expected a 32-character lowercase hexadecimal trace ticket or request ID".into(),
        );
    }
    Ok(u128::from_str_radix(value, 16)?)
}

pub struct CellObservation {
    pub outcome: String,
    pub value: u64,
    pub generation: u64,
    pub lease: Option<u64>,
    pub sequence: u64,
    pub lost: u64,
    pub events: Vec<CellEvent>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CellOperation {
    Inspect,
    Acquire,
    Replace,
    Release,
    Watch,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CellOutcome {
    Observed,
    Conflict,
    Busy,
    Applied,
    Restored,
    Exhausted,
    Superseded,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CellEvent {
    pub sequence: u64,
    pub operation: CellOperation,
    pub outcome: CellOutcome,
    pub value: u64,
    pub generation: u64,
}

fn cell_outcome(operation: &str, outcome: &str) -> Result<(CellOperation, CellOutcome)> {
    use CellOperation::*;
    use CellOutcome::*;
    let operation = match operation {
        "inspect" => Inspect,
        "acquire" => Acquire,
        "replace" => Replace,
        "release" => Release,
        "watch" => Watch,
        _ => return Err("Unknown cell operation".into()),
    };
    let outcome = match (operation, outcome) {
        (Inspect | Watch, "observed") => Observed,
        (Acquire | Replace, "conflict") => Conflict,
        (Acquire, "busy") => Busy,
        (Acquire | Replace, "applied") => Applied,
        (Release, "restored") => Restored,
        (Acquire | Replace | Release, "exhausted") => Exhausted,
        (Release, "superseded") => Superseded,
        _ => return Err("Invalid outcome for cell operation".into()),
    };
    Ok((operation, outcome))
}

fn cell_events(
    raw: &str,
    after: u64,
    sequence: u64,
    lost: u64,
    value: u64,
    generation: u64,
) -> Result<Vec<CellEvent>> {
    // The v3 fixture retains the latest 16 non-watch operations.
    const RETAINED: u64 = 16;
    let expected = sequence.saturating_sub(after);
    if lost != sequence.saturating_sub(RETAINED).saturating_sub(after) {
        return Err("Invalid cell watch loss count".into());
    }
    let mut events = Vec::with_capacity((expected - lost) as usize);
    for row in raw.split(',').filter(|_| !raw.is_empty()) {
        let parts: Vec<_> = row.split(':').collect();
        let [index, operation, outcome, value, generation] = parts.as_slice() else {
            return Err("Malformed cell watch event".into());
        };
        let index = index.parse()?;
        let (operation, outcome) = cell_outcome(operation, outcome)?;
        if events.len() as u64 == expected - lost
            || index != after + lost + events.len() as u64 + 1
            || operation == CellOperation::Watch
        {
            return Err("Invalid cell watch event sequence or operation".into());
        }
        events.push(CellEvent {
            sequence: index,
            operation,
            outcome,
            value: value.parse()?,
            generation: generation.parse()?,
        });
    }
    if events.len() as u64 != expected - lost
        || events
            .last()
            .is_some_and(|event| (event.value, event.generation) != (value, generation))
    {
        return Err("Cell watch events disagree with the observation".into());
    }
    Ok(events)
}

pub struct Trace {
    pub start_unix_ns: u128,
    pub window: Duration,
    pub total: u64,
    pub dropped: u64,
    pub events: Vec<PresentEvent>,
    pub results: BTreeMap<i32, u64>,
    pub other_results: u64,
}

pub struct PresentEvent {
    pub offset: Duration,
    pub thread_id: u32,
    pub vk_result: i32,
}

pub struct Receipt {
    pub response: Response,
    pub raw: String,
    pub roundtrip: Duration,
}

pub struct Endpoint {
    nonce: String,
    pid: u32,
    creation: u64,
    port: u16,
}

/// A successful read of a stock Vulkan executable range pinned by SHA-256 and RVA.
/// Snapshots can be compared after collection. Their identity refers to the session at collection time.
pub struct ImageCardSnapshot {
    nonce: String,
    pid: u32,
    creation: u64,
    card: String,
    rva: u32,
    bytes: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ImageByteRun<'a> {
    pub rva: u32,
    pub before: &'a [u8],
    pub after: &'a [u8],
}

impl ImageCardSnapshot {
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
    pub fn card(&self) -> &str {
        &self.card
    }
    pub fn rva(&self) -> u32 {
        self.rva
    }

    /// Return an exact byte array for little-endian scalar decoding by the caller.
    pub fn bytes_at<const N: usize>(&self, offset: usize) -> Option<[u8; N]> {
        self.bytes
            .get(offset..offset.checked_add(N)?)?
            .try_into()
            .ok()
    }

    pub fn diff<'a>(&'a self, after: &'a Self) -> Result<Vec<ImageByteRun<'a>>> {
        if self.nonce != after.nonce || self.pid != after.pid || self.creation != after.creation {
            return Err("Image snapshots belong to different renderer sessions".into());
        }
        if self.card != after.card || self.rva != after.rva || self.bytes.len() != after.bytes.len()
        {
            return Err("Image snapshots differ in pinned card or range".into());
        }

        let mut runs = Vec::new();
        let mut changes = self.bytes.iter().zip(&after.bytes).enumerate().peekable();
        while let Some((start, (before_byte, after_byte))) = changes.next() {
            if before_byte == after_byte {
                continue;
            }
            let mut end = start + 1;
            while changes
                .next_if(|(_, (before_byte, after_byte))| before_byte != after_byte)
                .is_some()
            {
                end += 1;
            }
            runs.push(ImageByteRun {
                rva: self.rva + start as u32,
                before: &self.bytes[start..end],
                after: &after.bytes[start..end],
            });
        }
        Ok(runs)
    }
}

pub fn cli() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    let [manifest, request, mode @ ..] = args.as_slice() else {
        return Err("Expected CANARY_RECEIPT REQUEST_HEX [status | present | trace-present | read-image RVA_HEX LENGTH | read-card CARD LENGTH | diff-card CARD LENGTH AFTER_REQUEST_HEX | diff-card-replies CARD LENGTH AFTER_REQUEST_HEX BEFORE_REPLY AFTER_REPLY | cell ...]".into());
    };
    if let [mode, card, length, after_request] = mode
        && mode == "diff-card"
    {
        let length = length.parse()?;
        validate_diff_requests(request, after_request)?;
        let endpoint = Endpoint::open(Path::new(manifest))?;
        let started = Instant::now();
        let before = endpoint.read_image_card(request, card, length)?;
        let before_us = started.elapsed().as_micros();
        let started = Instant::now();
        let after = endpoint.read_image_card(after_request, card, length)?;
        let after_us = started.elapsed().as_micros();
        let runs = before.diff(&after)?;
        println!(
            "schema=gatekit-vulkan-image-diff-v1\npid={}\nprocess_creation_filetime={}",
            endpoint.pid, endpoint.creation
        );
        println!(
            "scope=current-process-primary-text\nimage=bg3.exe\ncard={card}\nrva={:x}\nlength={length}",
            before.rva
        );
        println!(
            "before_request={request}\nafter_request={after_request}\nbefore_read_us={before_us}\nafter_read_us={after_us}"
        );
        print_image_diff(&before, &after, &runs);
        return Ok(());
    }
    if let [mode, card, length, after_request, before_reply, after_reply] = mode
        && mode == "diff-card-replies"
    {
        let length = length.parse()?;
        validate_diff_requests(request, after_request)?;
        let endpoint = Endpoint::open(Path::new(manifest))?;
        let before = endpoint.replay_image_card(
            request,
            card,
            length,
            &read_record(Path::new(before_reply), 4096)?,
        )?;
        let after = endpoint.replay_image_card(
            after_request,
            card,
            length,
            &read_record(Path::new(after_reply), 4096)?,
        )?;
        let runs = before.diff(&after)?;
        println!(
            "schema=gatekit-vulkan-image-diff-v1\nsource=replayed-read-card-replies\npid={}\nprocess_creation_filetime={}",
            endpoint.pid, endpoint.creation
        );
        println!(
            "scope=current-process-primary-text\nimage=bg3.exe\ncard={card}\nrva={:x}\nlength={length}",
            before.rva
        );
        println!("before_request={request}\nafter_request={after_request}");
        print_image_diff(&before, &after, &runs);
        return Ok(());
    }
    let (command, output) = match mode {
        [] => ("STATUS", None),
        [mode] if mode == "status" => ("STATUS", None),
        [mode] if mode == "present" => ("PRESENT", None),
        [mode] if mode == "trace-present" => ("TRACE_PRESENT", None),
        [mode, _] if mode == "trace-present-begin" => ("TRACE_PRESENT_BEGIN", None),
        [mode, _] if mode == "trace-present-end" => ("TRACE_PRESENT_END", None),
        [mode, rva, length] if mode == "read-image" => ("READ_IMAGE", Some((rva.as_str(), length.as_str()))),
        [mode, card, length] if mode == "read-card" => ("READ_IMAGE", Some((stock_card_rva(card)?, length.as_str()))),
        [mode, game, sample] if mode == "present" => ("PRESENT", Some((game.as_str(), sample.as_str()))),
        [mode, ..] if mode == "cell" => ("CELL", None),
        _ => return Err("Expected status, present, trace-present, trace-present-begin DURATION_MS, trace-present-end TICKET, read-image, read-card, diff-card, diff-card-replies, or cell".into()),
    };
    let endpoint = Endpoint::open(Path::new(manifest))?;
    let action = match command {
        "STATUS" => Request::Status,
        "PRESENT" => Request::Present,
        "TRACE_PRESENT" => Request::TracePresent,
        "TRACE_PRESENT_BEGIN" => Request::TracePresentBegin { duration_ms: mode[1].parse()? },
        "TRACE_PRESENT_END" => Request::TracePresentEnd { ticket: parse_trace_ticket(&mode[1])? },
        "CELL" => Request::Cell(CellRequest::parse(mode.iter().skip(1).map(String::as_str))
            .ok_or("Expected cell inspect | acquire EXPECTED GEN VALUE | replace EXPECTED GEN VALUE | release LEASE | watch AFTER")?),
        _ => {
            let (rva, length) = output.expect("read-image has range arguments");
            let rva = u32::from_str_radix(rva.strip_prefix("0x").unwrap_or(rva), 16)?;
            Request::ReadImage { rva, length: length.parse()? }
        }
    };
    let receipt = endpoint.request(request, action)?;
    match receipt.response {
        Response::Unavailable(reason) => {
            print!("{}", receipt.raw);
            return Err(match reason {
                Unavailable::PresentTimeout => {
                    io::Error::new(io::ErrorKind::TimedOut, "No presentation observed").into()
                }
                Unavailable::TraceWindow => "Vulkan trace window unavailable".into(),
                Unavailable::TraceBusy => "Vulkan presentation capture already has an owner".into(),
                Unavailable::TraceTicket => "Vulkan presentation capture ticket unavailable".into(),
                Unavailable::ImageRange => "Vulkan image range unavailable".into(),
            });
        }
        Response::Present(stack) => {
            if let Some((game, sample)) = output {
                let source = Path::new(game).canonicalize()?;
                if source.parent() != Path::new(manifest).canonicalize()?.parent() {
                    return Err("Workspace game record and canary receipt are in different session directories".into());
                }
                stack.export(&source, sample, endpoint.pid, endpoint.creation)?;
            }
        }
        _ => {}
    }
    print!("{}", receipt.raw);
    if let [mode, card, _] = mode
        && mode == "read-card"
    {
        println!(
            "card={card}\nclient_session_sha256={}",
            endpoint.session_fingerprint()
        );
    }
    println!("roundtrip_us={}", receipt.roundtrip.as_micros());
    Ok(())
}

impl Endpoint {
    pub fn open(manifest: &Path) -> Result<Self> {
        let ready = read_record(manifest, 1024)?;
        let fields = fields(&ready)?;
        if fields.get("schema") != Some(&"gatekit-vulkan-canary-v3")
            || fields.get("ready") != Some(&"true")
        {
            return Err("Endpoint receipt is incomplete".into());
        }
        let nonce = fields.get("nonce").ok_or("Nonce missing")?;
        if !(16..=64).contains(&nonce.len()) || !nonce.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err("Invalid session nonce".into());
        }
        let pid = fields.get("pid").ok_or("PID missing")?.parse()?;
        let creation = fields
            .get("process_creation_filetime")
            .ok_or("Process creation missing")?
            .parse()?;
        let port = fields.get("port").ok_or("Port missing")?.parse()?;
        if pid == 0 || creation == 0 || port == 0 {
            return Err("Invalid endpoint identity".into());
        }
        Ok(Self {
            nonce: (*nonce).to_owned(),
            pid,
            creation,
            port,
        })
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }
    pub fn creation_filetime(&self) -> u64 {
        self.creation
    }

    fn session_fingerprint(&self) -> String {
        use sha2::{Digest, Sha256};
        let identity = format!(
            "gatekit-vulkan-read-card-v1\n{}\n{}\n{}\n{}",
            self.pid, self.creation, self.port, self.nonce
        );
        image_hex(&Sha256::digest(identity.as_bytes()))
    }

    fn replay_image_card(
        &self,
        request: &str,
        card: &str,
        length: u32,
        reply: &str,
    ) -> Result<ImageCardSnapshot> {
        validate_request_id(request)?;
        let rva = u32::from_str_radix(stock_card_rva(card)?, 16)?;
        validate_image_range(rva, length)?;
        let normalized = reply
            .strip_prefix('\u{feff}')
            .unwrap_or(reply)
            .replace("\r\n", "\n");
        let (_, payload) = normalized
            .split_once("accepted=true\n")
            .ok_or("Missing accepted image reply")?;
        let capture = fields(payload)?;
        if capture.get("card").copied() != Some(card)
            || capture.get("client_session_sha256").copied()
                != Some(self.session_fingerprint().as_str())
        {
            return Err("Captured image card or endpoint session differs".into());
        }
        let response = self.decode(request, Request::ReadImage { rva, length }, &normalized)?;
        self.image_card_snapshot(card, response)
    }

    /// Reads the range beginning at a stock frame card via the in-process endpoint.
    pub fn read_image_card(
        &self,
        request: &str,
        card: &str,
        length: u32,
    ) -> Result<ImageCardSnapshot> {
        self.read_image_card_with_receipt(request, card, length)
            .map(|(snapshot, _)| snapshot)
    }

    /// Returns the exact validated server response alongside the typed image bytes.
    pub fn read_image_card_with_receipt(
        &self,
        request: &str,
        card: &str,
        length: u32,
    ) -> Result<(ImageCardSnapshot, String)> {
        let rva = u32::from_str_radix(stock_card_rva(card)?, 16)?;
        let Receipt { response, raw, .. } =
            self.request(request, Request::ReadImage { rva, length })?;
        Ok((self.image_card_snapshot(card, response)?, raw))
    }

    fn image_card_snapshot(&self, card: &str, response: Response) -> Result<ImageCardSnapshot> {
        let Response::Image { rva, bytes } = response else {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Vulkan image range unavailable",
            )
            .into());
        };
        if u32::from_str_radix(stock_card_rva(card)?, 16)? != rva {
            return Err("Image response does not begin at the pinned card".into());
        }
        Ok(ImageCardSnapshot {
            nonce: self.nonce.clone(),
            pid: self.pid,
            creation: self.creation,
            card: card.into(),
            rva,
            bytes,
        })
    }

    pub fn request(&self, request: &str, action: Request) -> Result<Receipt> {
        validate_request_id(request)?;
        let (command, limit) = match action {
            Request::Status => ("STATUS", 512),
            Request::Present => ("PRESENT", 512),
            Request::TracePresent => ("TRACE_PRESENT", 8192),
            Request::TracePresentBegin { duration_ms } => {
                parse_trace_ticket(request)?;
                if !(1..=10_000).contains(&duration_ms) {
                    return Err("Expected duration in 1..=10000 ms".into());
                }
                ("TRACE_PRESENT_BEGIN", 1024)
            }
            Request::TracePresentEnd { .. } => {
                parse_trace_ticket(request)?;
                ("TRACE_PRESENT_END", 8192)
            }
            Request::Cell(_) => ("CELL", 4096),
            Request::ReadImage { rva, length } => {
                validate_image_range(rva, length)?;
                ("READ_IMAGE", 2048)
            }
        };
        let Self { nonce, .. } = self;
        let line = match action {
            Request::ReadImage { rva, length } => {
                format!("{command} {nonce} {request} {rva:x} {length}\n")
            }
            Request::TracePresentBegin { duration_ms } => {
                format!("{command} {nonce} {request} {duration_ms}\n")
            }
            Request::TracePresentEnd { ticket } => {
                format!("{command} {nonce} {request} {ticket:032x}\n")
            }
            Request::Cell(action) => format!("{command} {nonce} {request} {}\n", action.wire()),
            _ => format!("{command} {nonce} {request}\n"),
        };
        let started = Instant::now();
        let response = match self.exchange(&line, limit) {
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted
                ) =>
            {
                // A lost reply may follow execution. Replay the same ID and command.
                self.exchange(&line, limit)?
            }
            result => result?,
        };
        if response.len() as u64 > limit {
            return Err("Canary response exceeds the size limit".into());
        }
        let observation = self.decode(request, action, &response)?;
        Ok(Receipt {
            response: observation,
            raw: response,
            roundtrip: started.elapsed(),
        })
    }

    fn exchange(&self, line: &str, limit: u64) -> io::Result<String> {
        let timeout = Duration::from_millis(500);
        let mut stream = TcpStream::connect_timeout(
            &SocketAddr::from((Ipv4Addr::LOCALHOST, self.port)),
            timeout,
        )?;
        stream.set_read_timeout(Some(Duration::from_millis(1500)))?;
        stream.set_write_timeout(Some(timeout))?;
        stream.write_all(line.as_bytes())?;
        let mut response = String::new();
        stream.take(limit + 1).read_to_string(&mut response)?;
        Ok(response)
    }

    fn decode(&self, request: &str, action: Request, response: &str) -> Result<Response> {
        let Self { pid, creation, .. } = self;
        if response
            == format!(
                "schema=gatekit-status-v1\nrequest={request}\npid={pid}\naccepted=false\nreason=receipt-capacity\n"
            )
        {
            return Err("Canary session reached its receipt capacity".into());
        }
        let prefix =
            format!("schema=gatekit-status-v1\nrequest={request}\npid={pid}\naccepted=true\n");
        let payload = response
            .strip_prefix(&prefix)
            .ok_or("Canary reply does not match the request and PID")?;
        let observation = if matches!(action, Request::Status) {
            if payload != "executed=status\nobserved=in-process-worker\n" {
                return Err(io::Error::other(
                    "Status response did not match the challenge and renderer PID",
                )
                .into());
            }
            Response::Status
        } else if let Request::Cell(action) = action {
            let fields = self::fields(payload)?;
            let get = |key| {
                fields
                    .get(key)
                    .copied()
                    .ok_or("Cell response is incomplete")
            };
            if get("executed")? != "cell"
                || get("scope")? != "gatekit-owned-fixture"
                || get("operation")? != action.label()
                || get("process_creation_filetime")?.parse::<u64>()? != *creation
            {
                return Err("Cell response scope or renderer lifetime differs".into());
            }
            let lease: u64 = get("lease")?.parse()?;
            let outcome = get("observed")?;
            cell_outcome(action.label(), outcome)?;
            let value = get("value")?.parse()?;
            let generation = get("generation")?.parse()?;
            let sequence = get("sequence")?.parse()?;
            let lost = get("lost")?.parse()?;
            let raw_events = get("events")?;
            if (lease != 0 && lease != generation) || generation > sequence {
                return Err("Invalid cell observation".into());
            }
            let events = match action {
                CellRequest::Watch { after } => {
                    cell_events(raw_events, after, sequence, lost, value, generation)?
                }
                _ if lost == 0 && raw_events.is_empty() => Vec::new(),
                _ => return Err("Unexpected cell watch history".into()),
            };
            Response::Cell(CellObservation {
                outcome: outcome.to_owned(),
                value,
                generation,
                lease: (lease != 0).then_some(lease),
                sequence,
                lost,
                events,
            })
        } else if let Request::ReadImage { rva, length } = action {
            let read = self::fields(payload)?;
            if read.get("executed") != Some(&"read-image")
                || read.get("scope") != Some(&"current-process-primary-text")
                || read.get("image") != Some(&"bg3.exe")
                || read
                    .get("rva")
                    .and_then(|value| u32::from_str_radix(value, 16).ok())
                    != Some(rva)
                || read.get("length").and_then(|value| value.parse().ok()) != Some(length)
                || read
                    .get("process_creation_filetime")
                    .and_then(|value| value.parse().ok())
                    != Some(*creation)
            {
                return Err(
                    "Read response did not match the scoped request and renderer lifetime".into(),
                );
            }
            match read.get("observed").copied() {
                Some("readable")
                    if read.get("image_sha256").copied() == stock_renderer_digest()
                        && read.get("hex").is_some_and(|bytes| {
                            bytes.len() == length as usize * 2
                                && bytes.bytes().all(|byte| byte.is_ascii_hexdigit())
                        }) =>
                {
                    let hex = read["hex"];
                    let bytes = (0..hex.len())
                        .step_by(2)
                        .map(|at| u8::from_str_radix(&hex[at..at + 2], 16))
                        .collect::<std::result::Result<Vec<_>, _>>()?;
                    Response::Image { rva, bytes }
                }
                Some("unavailable") => Response::Unavailable(Unavailable::ImageRange),
                _ => return Err("Invalid image read response".into()),
            }
        } else if matches!(
            action,
            Request::TracePresent
                | Request::TracePresentBegin { .. }
                | Request::TracePresentEnd { .. }
        ) {
            if matches!(action, Request::TracePresent)
                && payload == "executed=unknown\nobserved=trace-window-unavailable\n"
            {
                return Ok(Response::Unavailable(Unavailable::TraceWindow));
            }
            let trace = self::fields(payload)?;
            let (executed, observed) = match action {
                Request::TracePresentBegin { .. } => ("trace-present-begin", "window-armed"),
                Request::TracePresentEnd { .. } => ("trace-present-end", "window-complete"),
                _ => ("trace-present", "window-complete"),
            };
            let ticket = match action {
                Request::TracePresentBegin { .. } => Some(parse_trace_ticket(request)?),
                Request::TracePresentEnd { ticket } => Some(ticket),
                _ => None,
            };
            if trace.get("executed") != Some(&executed) {
                return Err("Trace response action does not match".into());
            }
            if let Some(ticket) = ticket {
                if parse_trace_ticket(trace.get("ticket").ok_or("Missing trace ticket")?)? != ticket
                    || trace
                        .get("process_creation_filetime")
                        .and_then(|value| value.parse().ok())
                        != Some(*creation)
                {
                    return Err("Trace ticket or renderer lifetime differs".into());
                }
                let unavailable = match (executed, trace.get("observed").copied()) {
                    (_, Some("trace-window-unavailable")) => Some(Unavailable::TraceWindow),
                    ("trace-present-begin", Some("trace-window-busy")) => {
                        Some(Unavailable::TraceBusy)
                    }
                    ("trace-present-end", Some("trace-ticket-unavailable")) => {
                        Some(Unavailable::TraceTicket)
                    }
                    _ => None,
                };
                if let Some(reason) = unavailable {
                    return Ok(Response::Unavailable(reason));
                }
            }
            if trace.get("observed") != Some(&observed)
                || trace.get("api") != Some(&"vkQueuePresentKHR")
                || trace.get("scope") != Some(&"layer-return-observations-all-threads")
            {
                return Err("Trace response did not match the challenge and renderer PID".into());
            }
            let number = |key| -> Result<u64> {
                Ok(trace.get(key).ok_or("Missing trace counter")?.parse()?)
            };
            let start_unix_ns = trace
                .get("start_unix_ns")
                .ok_or("Missing trace start time")?
                .parse()?;
            if let Request::TracePresentBegin { duration_ms } = action {
                let max_window = Duration::from_nanos(number("max_window_ns")?);
                if !(1..=10_000).contains(&duration_ms)
                    || max_window != Duration::from_millis(duration_ms)
                {
                    return Err("Trace maximum duration differs from request".into());
                }
                return Ok(Response::TracePresentBegun {
                    ticket: ticket.expect("begin has ticket"),
                    start_unix_ns,
                    max_window,
                });
            }
            let (total, retained, dropped) =
                (number("total")?, number("retained")?, number("dropped")?);
            if retained > 64
                || retained.checked_add(dropped) != Some(total)
                || trace.keys().filter(|key| key.starts_with("event_")).count() as u64 != retained
            {
                return Err("Trace counters and retained records disagree".into());
            }
            let window = Duration::from_nanos(number("window_ns")?);
            let mut events = Vec::with_capacity(retained as usize);
            for index in 1..=retained {
                let field = format!("event_{index}");
                let event = trace.get(field.as_str()).ok_or("Missing trace event")?;
                let mut fields = event.split(',');
                let offset =
                    Duration::from_nanos(fields.next().ok_or("Missing event offset")?.parse()?);
                let thread_id = fields.next().ok_or("Missing event thread ID")?.parse()?;
                let vk_result = fields.next().ok_or("Missing event VkResult")?.parse()?;
                if fields.next().is_some() || offset >= window || thread_id == 0 {
                    return Err("Malformed trace event".into());
                }
                events.push(PresentEvent {
                    offset,
                    thread_id,
                    vk_result,
                });
            }
            let mut results = BTreeMap::new();
            let other_results = number("result_other")?;
            for (key, count) in &trace {
                if let Some(code) = key.strip_prefix("result_").filter(|code| *code != "other")
                    && results.insert(code.parse()?, count.parse()?).is_some()
                {
                    return Err("Duplicate VkResult".into());
                }
            }
            let counted = results
                .values()
                .try_fold(other_results, |sum, count| sum.checked_add(*count));
            if counted != Some(total) {
                return Err("Trace result counts disagree with total".into());
            }
            let capture = Trace {
                start_unix_ns,
                window,
                total,
                dropped,
                events,
                results,
                other_results,
            };
            if let Request::TracePresentEnd { ticket } = action {
                let completion = match trace.get("completion").copied() {
                    Some("ended") => TraceCompletion::Ended,
                    Some("expired") if !window.is_zero() => TraceCompletion::Expired,
                    _ => return Err("Invalid trace completion".into()),
                };
                if window > Duration::from_secs(10) {
                    return Err("Trace exceeds maximum duration".into());
                }
                Response::TracePresentEnded {
                    ticket,
                    completion,
                    trace: capture,
                }
            } else {
                Response::TracePresent(capture)
            }
        } else {
            if payload == "executed=unknown\nobserved=timeout\n" {
                Response::Unavailable(Unavailable::PresentTimeout)
            } else {
                Response::Present(Capture::parse(payload)?)
            }
        };
        Ok(observation)
    }
}

fn validate_request_id(request: &str) -> Result<()> {
    if !(16..=32).contains(&request.len()) || !request.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err("Expected a 16–32 digit hexadecimal request ID".into());
    }
    Ok(())
}

fn validate_image_range(rva: u32, length: u32) -> Result<()> {
    if !(1..=512).contains(&length) || rva.checked_add(length).is_none() {
        return Err("Expected nonoverflowing 1–512 byte range".into());
    }
    Ok(())
}

fn validate_diff_requests(before: &str, after: &str) -> Result<()> {
    validate_request_id(before)?;
    validate_request_id(after)?;
    if before.eq_ignore_ascii_case(after) {
        return Err("Expected distinct before and after request IDs".into());
    }
    Ok(())
}

fn image_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(encoded, "{byte:02x}").expect("writing to a String is infallible");
    }
    encoded
}

fn print_image_diff(
    before: &ImageCardSnapshot,
    after: &ImageCardSnapshot,
    runs: &[ImageByteRun<'_>],
) {
    println!(
        "before_hex={}\nafter_hex={}\nchanged_runs={}",
        image_hex(before.bytes()),
        image_hex(after.bytes()),
        runs.len()
    );
    for (index, run) in runs.iter().enumerate() {
        println!(
            "run_{}={:x},{},{}",
            index + 1,
            run.rva,
            image_hex(run.before),
            image_hex(run.after)
        );
    }
}

fn stock_renderer_digest() -> Option<&'static str> {
    STOCK.lines().find_map(|line| line.strip_suffix(" bg3.exe"))
}

fn stock_card_rva(card: &str) -> io::Result<&str> {
    if let Some((digest, rva)) = card
        .strip_prefix("sampled-frame.")
        .and_then(|pair| pair.split_once('.'))
        && Some(digest) == stock_renderer_digest()
        && rva.len() == 8
        && rva
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Ok(rva);
    }
    Err(io::Error::other(
        "Expected a sampled frame card for this stock Vulkan image",
    ))
}

fn read_record(path: &Path, limit: u64) -> io::Result<String> {
    let mut record = String::new();
    if File::open(path)?
        .take(limit + 1)
        .read_to_string(&mut record)? as u64
        > limit
    {
        return Err(io::Error::other("Record exceeds its size limit"));
    }
    Ok(record)
}

fn fields(text: &str) -> io::Result<BTreeMap<&str, &str>> {
    let mut fields = BTreeMap::new();
    for line in text.lines() {
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| io::Error::other("Malformed record field"))?;
        if key.is_empty() || fields.insert(key, value).is_some() {
            return Err(io::Error::other("Duplicate or blank record field"));
        }
    }
    Ok(fields)
}

pub struct Capture {
    pub tid: u32,
    pub timestamp: u64,
    pub frames: Vec<Option<u32>>,
}

impl Capture {
    fn parse(payload: &str) -> Result<Self> {
        let data = fields(payload)?;
        if data.get("executed") != Some(&"vkQueuePresentKHR")
            || data.get("observed") != Some(&"successful-presentation")
        {
            return Err(
                "Presentation response did not match the challenge and renderer PID".into(),
            );
        }
        let tid: u32 = data.get("thread_id").ok_or("Thread missing")?.parse()?;
        let timestamp: u64 = data
            .get("capture_unix_ns")
            .ok_or("Capture timestamp missing")?
            .parse()?;
        let frames = data
            .get("stack")
            .ok_or("Stack missing")?
            .split(',')
            .map(|value| {
                if value == "?" {
                    Ok(None)
                } else {
                    u32::from_str_radix(value, 16).map(Some)
                }
            })
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if frames.len() > 24 || tid == 0 || timestamp == 0 {
            return Err("Invalid capture bounds".into());
        }
        Ok(Self {
            tid,
            timestamp,
            frames,
        })
    }

    fn export(&self, game: &Path, sample: &str, pid: u32, creation: u64) -> Result<()> {
        let record = read_record(game, 4096)?;
        let data = fields(&record)?;
        let exe = data
            .get("executable_sha256")
            .ok_or("Renderer hash missing")?;
        let session = data.get("session").ok_or("Workspace session missing")?;
        let started: u64 = data
            .get("started_unix_ns")
            .ok_or("Workspace launch time missing")?
            .parse()?;
        let created = creation
            .checked_sub(116_444_736_000_000_000)
            .and_then(|time| time.checked_mul(100));
        if data.get("renderer") != Some(&"vulkan")
            || data.get("record_complete") != Some(&"true")
            || data.get("game_pid").and_then(|value| value.parse().ok()) != Some(pid)
            || !created.is_some_and(|created| {
                (started..=self.timestamp).contains(&created) && created - started <= 10_000_000_000
            })
            || session.is_empty()
            || session.len() > 96
            || !session
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
            || exe.len() != 64
            || !exe
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        {
            return Err("Workspace game record does not match the canary PID and renderer".into());
        }
        let mut out = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(sample)?;
        writeln!(
            out,
            "gatekit-sampled-stack-v2\n{session}\tvulkan\t{exe}\t{pid}\t{}\t{}\tunknown\t{creation}",
            self.tid, self.timestamp
        )?;
        for frame in &self.frames {
            match frame {
                Some(rva) => writeln!(out, "{exe}\t{rva:x}")?,
                None => writeln!(out, "?")?,
            }
        }
        // A finite on-hook stack does not establish a fully resolved tail.
        writeln!(out, "?")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_requires_matching_capture_and_revalidates_wire_reply() -> Result<()> {
        let mut endpoint = Endpoint {
            nonce: "aabbccddeeff0011".into(),
            pid: 19,
            creation: 123,
            port: 10000,
        };
        let digest = stock_renderer_digest().unwrap();
        let card = format!("sampled-frame.{digest}.00001100");
        let request = "66778899aabbccdd";
        let reply = format!(
            "schema=gatekit-status-v1\nrequest={request}\npid=19\naccepted=true\nexecuted=read-image\nimage=bg3.exe\nscope=current-process-primary-text\nrva=1100\nlength=1\nobserved=readable\nimage_sha256={digest}\nhex=77\nprocess_creation_filetime=123\ncard={card}\nclient_session_sha256={}\nroundtrip_us=12\n",
            endpoint.session_fingerprint()
        );
        assert_eq!(
            endpoint
                .replay_image_card(request, &card, 1, &reply)?
                .bytes(),
            [0x77]
        );
        assert_eq!(
            endpoint
                .replay_image_card(request, &card, 1, &reply.replace('\n', "\r\n"))?
                .bytes(),
            [0x77]
        );
        assert!(
            endpoint
                .replay_image_card(request, &card, 2, &reply)
                .is_err()
        );
        assert!(
            endpoint
                .replay_image_card("0011223344556677", &card, 1, &reply)
                .is_err()
        );
        assert!(
            endpoint
                .replay_image_card(
                    request,
                    &card,
                    1,
                    &reply.replace("filetime=123", "filetime=456")
                )
                .is_err()
        );
        endpoint.nonce = "0011eeffccddaabb".into();
        assert!(
            endpoint
                .replay_image_card(request, &card, 1, &reply)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn image_diff_requires_two_distinct_well_formed_request_ids() {
        let before = "aabbccddeeff0011";
        assert!(validate_diff_requests(before, "1122334455667788").is_ok());
        assert!(validate_diff_requests(before, "AABBCCDDEEFF0011").is_err());
        assert!(validate_diff_requests(before, "bad").is_err());
        assert_eq!(image_hex(&[0, 0x77, 0xff]), "0077ff");
    }

    #[test]
    fn verifies_watch_history_and_reports_typed_events() -> Result<()> {
        let endpoint = Endpoint {
            nonce: "aabbccddeeff0011".into(),
            pid: 19,
            creation: 123,
            port: 10000,
        };
        let mut cell = crate::cell::Cell::default();
        for _ in 0..16 {
            cell.execute(CellRequest::Inspect, endpoint.creation);
        }
        cell.execute(
            CellRequest::Acquire {
                expected: 0,
                generation: 0,
                value: 8,
            },
            endpoint.creation,
        );
        let request = "66778899aabbccdd";
        let decode = |action, payload: &str| {
            endpoint.decode(
                request,
                Request::Cell(action),
                &format!(
                    "schema=gatekit-status-v1\nrequest={request}\npid=19\naccepted=true\n{payload}"
                ),
            )
        };
        let watch = CellRequest::Watch { after: 0 };
        let payload = cell.execute(watch, endpoint.creation);
        let Response::Cell(receipt) = decode(watch, &payload)? else {
            panic!("Expected cell response");
        };
        assert_eq!(receipt.lost, 1);
        assert_eq!(receipt.events.len(), 16);
        assert_eq!(receipt.events[0].sequence, 2);
        assert_eq!(
            receipt.events.last(),
            Some(&CellEvent {
                sequence: 17,
                operation: CellOperation::Acquire,
                outcome: CellOutcome::Applied,
                value: 8,
                generation: 1,
            })
        );
        for (from, to) in [
            ("lost=1", "lost=2"),
            ("2:inspect", "3:inspect"),
            ("acquire:applied", "release:applied"),
            ("17:acquire:applied:8", "17:acquire:applied:9"),
        ] {
            assert!(
                decode(watch, &payload.replacen(from, to, 1)).is_err(),
                "{from}"
            );
        }
        let future = CellRequest::Watch { after: u64::MAX };
        assert!(
            matches!(decode(future, &cell.execute(future, endpoint.creation))?,
            Response::Cell(receipt) if receipt.events.is_empty() && receipt.lost == 0)
        );
        Ok(())
    }

    #[test]
    fn only_stock_vulkan_image_cards_are_addressable() {
        let digest = stock_renderer_digest().unwrap();
        let accepted = format!("sampled-frame.{digest}.040a5a0e");
        assert_eq!(stock_card_rva(&accepted).unwrap(), "040a5a0e");
        assert!(stock_card_rva(&accepted.replace("040a5a0e", "zzzzzzzz")).is_err());
        let other_image = format!("sampled-frame.{}.040a5a0e", "b".repeat(64));
        assert!(stock_card_rva(&other_image).is_err());
    }

    #[test]
    fn decodes_typed_responses_and_rejects_wrong_lifetime() -> Result<()> {
        let endpoint = Endpoint {
            nonce: "aabbccddeeff0011".into(),
            pid: 19,
            creation: 123,
            port: 10000,
        };
        let request = "66778899aabbccdd";
        let response_prefix =
            format!("schema=gatekit-status-v1\nrequest={request}\npid=19\naccepted=true\n");
        let decode = |action, payload: &str| {
            endpoint.decode(request, action, &format!("{response_prefix}{payload}"))
        };
        let status = "executed=status\nobserved=in-process-worker\n";
        let present = "executed=vkQueuePresentKHR\nobserved=successful-presentation\nthread_id=42\ncapture_unix_ns=555\nstack=1200,?\n";
        let trace = "executed=trace-present\nobserved=window-complete\napi=vkQueuePresentKHR\nscope=layer-return-observations-all-threads\nstart_unix_ns=444\nwindow_ns=250000000\ntotal=1\nretained=1\ndropped=0\nresult_0=1\nresult_other=0\nevent_1=25,42,0\n";
        let digest = stock_renderer_digest().unwrap();
        let image = format!(
            "executed=read-image\nimage=bg3.exe\nscope=current-process-primary-text\nrva=1100\nlength=2\nobserved=readable\nimage_sha256={digest}\nhex=77ff\n"
        );
        assert!(matches!(decode(Request::Status, status)?, Response::Status));
        assert!(
            matches!(decode(Request::Present, present)?, Response::Present(stack) if stack.frames == [Some(0x1200), None])
        );
        assert!(
            matches!(decode(Request::TracePresent, trace)?, Response::TracePresent(trace) if trace.total == 1 && trace.events[0].thread_id == 42)
        );
        let request_image = || Request::ReadImage {
            rva: 0x1100,
            length: 2,
        };
        assert!(
            matches!(decode(request_image(), &format!("{image}process_creation_filetime=123\n"))?, Response::Image { bytes, .. } if bytes == [0x77, 0xff])
        );
        assert!(
            decode(
                request_image(),
                &format!("{image}process_creation_filetime=456\n")
            )
            .is_err()
        );
        assert!(
            endpoint
                .decode(
                    "wrong",
                    Request::Status,
                    &format!("{response_prefix}{status}")
                )
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn validates_presentation_trace_owner_and_completion() -> Result<()> {
        let endpoint = Endpoint {
            nonce: "aabbccddeeff0011".into(),
            pid: 19,
            creation: 123,
            port: 10000,
        };
        let request = "0123456789abcdef0123456789abcdef";
        let ticket = parse_trace_ticket(request)?;
        let prefix =
            format!("schema=gatekit-status-v1\nrequest={request}\npid=19\naccepted=true\n");
        let binding = format!("ticket={request}\nprocess_creation_filetime=123\n");
        let scope = "api=vkQueuePresentKHR\nscope=layer-return-observations-all-threads\nstart_unix_ns=444\n";
        let begun = format!(
            "{prefix}executed=trace-present-begin\nobserved=window-armed\n{binding}{scope}max_window_ns=2000000\n"
        );
        assert!(
            matches!(endpoint.decode(request, Request::TracePresentBegin { duration_ms: 2 }, &begun)?, Response::TracePresentBegun { ticket: observed, max_window, .. } if observed == ticket && max_window == Duration::from_millis(2))
        );
        assert!(
            endpoint
                .decode(
                    request,
                    Request::TracePresentBegin { duration_ms: 3 },
                    &begun
                )
                .is_err()
        );
        let ended = format!(
            "{prefix}executed=trace-present-end\nobserved=window-complete\n{binding}{scope}completion=expired\nwindow_ns=2000000\ntotal=0\nretained=0\ndropped=0\nresult_other=0\n"
        );
        let end = || Request::TracePresentEnd { ticket };
        assert!(
            matches!(endpoint.decode(request, end(), &ended)?, Response::TracePresentEnded { completion: TraceCompletion::Expired, trace, .. } if trace.total == 0)
        );
        assert!(
            endpoint
                .decode(
                    request,
                    end(),
                    &ended.replace("filetime=123", "filetime=124")
                )
                .is_err()
        );
        assert!(
            endpoint
                .decode(
                    request,
                    Request::TracePresentEnd { ticket: ticket + 1 },
                    &ended
                )
                .is_err()
        );
        let unavailable = format!(
            "{prefix}executed=trace-present-end\nobserved=trace-ticket-unavailable\n{binding}"
        );
        assert!(matches!(
            endpoint.decode(request, end(), &unavailable)?,
            Response::Unavailable(Unavailable::TraceTicket)
        ));
        Ok(())
    }

    #[test]
    fn compares_validated_image_card_snapshots() -> Result<()> {
        let mut endpoint = Endpoint {
            nonce: "aabbccddeeff0011".into(),
            pid: 19,
            creation: 123,
            port: 10000,
        };
        let digest = stock_renderer_digest().unwrap();
        let read = |endpoint: &Endpoint, rva, length, hex: &str| {
            let request = "66778899aabbccdd";
            let pid = endpoint.pid;
            let creation = endpoint.creation;
            let card = format!("sampled-frame.{digest}.{rva:08x}");
            let wire = format!(
                "schema=gatekit-status-v1\nrequest={request}\npid={pid}\naccepted=true\nexecuted=read-image\nimage=bg3.exe\nscope=current-process-primary-text\nrva={rva:x}\nlength={length}\nobserved=readable\nimage_sha256={digest}\nhex={hex}\nprocess_creation_filetime={creation}\n"
            );
            let response = endpoint.decode(request, Request::ReadImage { rva, length }, &wire)?;
            endpoint.image_card_snapshot(&card, response)
        };
        let before = read(&endpoint, 0x1100, 4, "01020304")?;
        let after = read(&endpoint, 0x1100, 4, "11120314")?;
        assert_eq!(before.rva(), 0x1100);
        assert!(before.card().ends_with("00001100"));
        assert_eq!(before.bytes_at(1).map(u16::from_le_bytes), Some(0x0302));
        assert_eq!(before.bytes_at::<2>(3), None);
        assert_eq!(before.bytes_at::<2>(usize::MAX), None);
        assert!(before.diff(&before)?.is_empty());
        assert_eq!(
            before.diff(&after)?,
            [
                ImageByteRun {
                    rva: 0x1100,
                    before: &[1, 2],
                    after: &[0x11, 0x12]
                },
                ImageByteRun {
                    rva: 0x1103,
                    before: &[4],
                    after: &[0x14]
                },
            ]
        );
        assert!(
            before
                .diff(&read(&endpoint, 0x1101, 4, "01020304")?)
                .is_err()
        );
        assert!(before.diff(&read(&endpoint, 0x1100, 2, "0102")?).is_err());
        endpoint.creation += 1;
        assert!(
            before
                .diff(&read(&endpoint, 0x1100, 4, "01020304")?)
                .is_err()
        );
        endpoint.creation -= 1;
        endpoint.nonce = "0011eeffccddaabb".into();
        assert!(
            before
                .diff(&read(&endpoint, 0x1100, 4, "01020304")?)
                .is_err()
        );
        Ok(())
    }
}
