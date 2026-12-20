#[cfg(all(windows, target_arch = "x86_64"))]
#[path = "gatekit-research-vulkan/pseudocode.rs"]
mod pseudocode;

#[cfg(all(windows, target_arch = "x86_64"))]
mod windows {
    use gatekit_host::{
        fresh_decompile::RetDec,
        research::{Command, RecordOutcome, parse_command, selected_rva},
    };
    use gatekit_vulkan_canary::client::{Endpoint, Request, Response, Result, TraceCompletion};
    use std::{
        env, fs,
        io::{self, BufRead, Write},
        path::{Path, PathBuf},
        process,
        time::{SystemTime, UNIX_EPOCH},
    };

    pub fn run() -> Result<()> {
        let arguments: Vec<_> = env::args().skip(1).collect();
        let [manifest, card, options @ ..] = arguments.as_slice() else {
            return Err(
                "Expected VULKAN_MANIFEST STOCK_CARD; stdin lines are REQUEST_ID COMMAND".into(),
            );
        };
        let views = match options {
            [] => None,
            [flag, _, _] if flag == "--retdec" => None,
            [flag, db, objdump, work] if flag == "--views" => Some(Views {
                database: PathBuf::from(db),
                objdump: PathBuf::from(objdump),
                work: fs::canonicalize(work)?,
            }),
            _ => {
                return Err(
                    "Expected optional --views EXACT_DB ABS_OBJDUMP OWNED_WORK_DIRECTORY".into(),
                );
            }
        };
        let endpoint = Endpoint::open(Path::new(manifest))?;
        let mut input = io::stdin().lock();
        let mut output = io::stdout().lock();
        let mut capture = Capture {
            views,
            decompiler: match options {
                [flag, tool, work] if flag == "--retdec" => {
                    Some(RetDec::open(Path::new(tool), Path::new(work))?)
                }
                _ => None,
            },
            ..Capture::default()
        };
        writeln!(
            output,
            "pid={} process_creation_filetime={}",
            endpoint.pid(),
            endpoint.creation_filetime()
        )?;
        output.flush()?;
        loop {
            let mut bytes = Vec::new();
            use io::Read;
            if (&mut input).take(8230).read_until(b'\n', &mut bytes)? == 0 {
                return Ok(());
            }
            if bytes.last() != Some(&b'\n') {
                return Err("Incomplete or oversized command line".into());
            }
            let line = std::str::from_utf8(&bytes)?.trim_end_matches(&['\r', '\n'][..]);
            let (id, source) = line.split_once(' ').ok_or("Expected REQUEST_ID COMMAND")?;
            let outcome = match execute(&endpoint, card, &mut capture, id, source) {
                Ok((outcome, text)) => {
                    write!(output, "{text}")?;
                    outcome
                }
                Err(error) => {
                    writeln!(
                        output,
                        "request={id}\nerror={}",
                        error.to_string().replace(['\r', '\n'], " ")
                    )?;
                    RecordOutcome::from_error(error.as_ref())
                }
            };
            writeln!(
                output,
                "record_outcome={}\nrecord_complete=true",
                outcome.as_str()
            )?;
            output.flush()?;
        }
    }

    #[derive(Default)]
    struct Capture {
        handle: u64,
        ticket: Option<(u128, String)>,
        views: Option<Views>,
        decompiler: Option<RetDec>,
    }

    struct Views {
        database: PathBuf,
        objdump: PathBuf,
        work: PathBuf,
    }

    impl Views {
        fn render(&self, card: &str, mut raw: String) -> Result<String> {
            let exe = env::current_exe()?;
            let tools = exe.parent().ok_or("Cannot locate sibling display tools")?;
            let unique = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
            let path = self.work.join(format!(
                "gatekit-research-{}-{unique}.capture",
                process::id()
            ));
            let mut file = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&path)?;
            if !raw.ends_with('\n') {
                raw.push('\n');
            }
            raw.push_str(&format!("card={card}\n"));
            let written = file.write_all(raw.as_bytes());
            drop(file);
            let assembly = written.and_then(|()| {
                process::Command::new(tools.join("gatekit-code-window.exe"))
                    .arg("--live")
                    .arg(&path)
                    .arg(&self.objdump)
                    .output()
            });
            fs::remove_file(&path)?;
            let assembly = assembly.and_then(|output| {
                if output.status.success() {
                    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
                } else {
                    Err(io::Error::other(
                        String::from_utf8_lossy(&output.stderr).into_owned(),
                    ))
                }
            });
            let render = |result: Result<String>, description: &str| match result {
                Ok(text) => format!("view={description}\n{text}\n"),
                Err(error) => {
                    let reason = error
                        .to_string()
                        .replace(['\r', '\n'], " ")
                        .chars()
                        .take(512)
                        .collect::<String>();
                    format!("view={description}\nstatus=unavailable\nreason={reason}\n")
                }
            };
            let historical = super::pseudocode::render(&self.database, card);
            Ok(
                render(assembly.map_err(Into::into), "captured-live-assembly")
                    + &render(historical, "historical-inferred-pseudocode"),
            )
        }
    }

    fn execute(
        endpoint: &Endpoint,
        card: &str,
        capture: &mut Capture,
        id: &str,
        source: &str,
    ) -> Result<(RecordOutcome, String)> {
        let command = parse_command(source)?;
        let fresh = matches!(command, Command::Decompile { .. });
        match command {
            Command::Code { module_rva, length } | Command::Decompile { module_rva, length } => {
                selected_rva(card, module_rva).ok_or("Code RVA differs from the selected frame")?;
                let (snapshot, raw) =
                    endpoint.read_image_card_with_receipt(id, card, length.try_into()?)?;
                let hex: String = snapshot
                    .bytes()
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect();
                let mut report = format!(
                    "request={id}\npid={}\nprocess_creation_filetime={}\ncard={}\nobservation=live-primary-text\nmodule_rva={:#x}\nhex={hex}\n",
                    endpoint.pid(),
                    endpoint.creation_filetime(),
                    snapshot.card(),
                    snapshot.rva()
                );
                if let Some(views) = &capture.views {
                    report.push_str(&views.render(card, raw)?);
                }
                if fresh {
                    let tool = capture
                        .decompiler
                        .as_ref()
                        .ok_or("Supply --retdec TOOL OWNED_WORK_DIRECTORY")?;
                    report.push_str(&tool.render(snapshot.rva(), snapshot.bytes())?);
                    report.push('\n');
                }
                Ok((RecordOutcome::Success, report))
            }
            Command::Begin(duration) => {
                if capture
                    .ticket
                    .as_ref()
                    .is_some_and(|(_, owner)| owner != id)
                {
                    return Err("Finish this console's current presentation window first".into());
                }
                let receipt = endpoint.request(
                    id,
                    Request::TracePresentBegin {
                        duration_ms: duration.as_millis().try_into()?,
                    },
                )?;
                if let Response::TracePresentBegun { ticket: owner, .. } = receipt.response {
                    if capture.ticket.is_none() {
                        capture.handle = capture
                            .handle
                            .checked_add(1)
                            .ok_or("Console ticket space exhausted")?;
                    }
                    capture.ticket = Some((owner, id.into()));
                    Ok((
                        RecordOutcome::Success,
                        format!("{}capture_ticket={}\n", receipt.raw, capture.handle),
                    ))
                } else {
                    Ok((RecordOutcome::Unavailable, receipt.raw))
                }
            }
            Command::End(handle) if handle.get() == capture.handle => {
                let (owner, _) = capture
                    .ticket
                    .as_ref()
                    .ok_or("This console has no presentation window")?;
                let receipt = endpoint.request(id, Request::TracePresentEnd { ticket: *owner })?;
                let outcome = match receipt.response {
                    Response::TracePresentEnded { completion, .. } => {
                        capture.ticket = None;
                        if matches!(completion, TraceCompletion::Expired) {
                            RecordOutcome::Timeout
                        } else {
                            RecordOutcome::Success
                        }
                    }
                    _ => RecordOutcome::Unavailable,
                };
                Ok((outcome, receipt.raw))
            }
            Command::End(_) => Err("Unknown console presentation ticket".into()),
            _ => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "The Vulkan presentation and module endpoint has no game-object authority",
            )
            .into()),
        }
    }

    #[cfg(test)]
    #[test]
    #[ignore = "requires permission to bind an owned loopback port"]
    fn typed_commands_roundtrip_against_owned_mock_endpoint() -> Result<()> {
        use std::{fs, net::TcpListener, thread};
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let port = listener.local_addr()?.port();
        let manifest = std::env::current_exe()?.with_file_name(format!(
            "gatekit-research-mock-{}-{port}.txt",
            std::process::id()
        ));
        let nonce = "11111111111111111111111111111111";
        let begin = "22222222222222222222222222222222";
        let read = "33333333333333333333333333333333";
        let end = "44444444444444444444444444444444";
        let sha = "e37dacd2fe5e9b781e44de7220266b9228f23f52c20f73099e9facb2e62ecda0";
        let card = format!("sampled-frame.{sha}.04e7b670");
        write!(
            fs::File::create_new(&manifest)?,
            "schema=gatekit-vulkan-canary-v3\nready=true\nnonce={nonce}\npid=19\nprocess_creation_filetime=123\nport={port}\n"
        )?;
        let endpoint = Endpoint::open(&manifest);
        fs::remove_file(&manifest)?;
        let endpoint = endpoint?;
        let server = thread::spawn(move || -> Result<()> {
            let scope = "api=vkQueuePresentKHR\nscope=layer-return-observations-all-threads\nstart_unix_ns=444\n";
            for (expected, request, body) in [
                (
                    format!("TRACE_PRESENT_BEGIN {nonce} {begin} 2\n"),
                    begin,
                    format!(
                        "executed=trace-present-begin\nobserved=window-armed\nticket={begin}\nprocess_creation_filetime=123\n{scope}max_window_ns=2000000\n"
                    ),
                ),
                (
                    format!("READ_IMAGE {nonce} {read} 4e7b670 2\n"),
                    read,
                    format!(
                        "executed=read-image\nimage=bg3.exe\nscope=current-process-primary-text\nrva=4e7b670\nlength=2\nobserved=readable\nimage_sha256={sha}\nhex=4883\nprocess_creation_filetime=123\n"
                    ),
                ),
                (
                    format!("TRACE_PRESENT_END {nonce} {end} {begin}\n"),
                    end,
                    format!(
                        "executed=trace-present-end\nobserved=window-complete\nticket={begin}\ncompletion=expired\nprocess_creation_filetime=123\n{scope}window_ns=2000000\ntotal=0\nretained=0\ndropped=0\nresult_other=0\n"
                    ),
                ),
            ] {
                let (mut stream, _) = listener.accept()?;
                let mut line = String::new();
                io::BufReader::new(&stream).read_line(&mut line)?;
                assert_eq!(line, expected);
                write!(
                    stream,
                    "schema=gatekit-status-v1\nrequest={request}\npid=19\naccepted=true\n{body}"
                )?;
            }
            Ok(())
        });
        let mut capture = Capture::default();
        let denied = execute(&endpoint, &card, &mut capture, begin, "snapshot").unwrap_err();
        assert_eq!(
            RecordOutcome::from_error(denied.as_ref()),
            RecordOutcome::Unavailable
        );
        assert!(execute(&endpoint, &card, &mut capture, read, "code 1 2").is_err());
        let dx_card = "sampled-frame.6fa3cd43e1ade63c49d7ab9d82231f6e60ff5fc906db62c1be76cd926f37af00.04e7b670";
        assert!(execute(&endpoint, dx_card, &mut capture, read, "code 2").is_err());
        assert!(
            execute(&endpoint, &card, &mut capture, begin, "begin 2")?
                .1
                .contains("capture_ticket=1")
        );
        assert!(
            execute(&endpoint, &card, &mut capture, read, "code 2")?
                .1
                .contains("hex=4883")
        );
        let (outcome, report) = execute(&endpoint, &card, &mut capture, end, "end 1")?;
        assert_eq!(outcome, RecordOutcome::Timeout);
        assert!(report.contains("completion=expired"));
        server.join().expect("owned mock thread panicked")?;
        Ok(())
    }
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn main() -> gatekit_vulkan_canary::client::Result<()> {
    windows::run()
}

#[cfg(not(all(windows, target_arch = "x86_64")))]
fn main() {
    eprintln!("The Vulkan research endpoint requires Windows x64");
}
