#[cfg(all(windows, target_arch = "x86_64"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use gatekit_host::{
        fresh_decompile::RetDec,
        research::{Command, RecordOutcome, frame_card, parse_command, selected_rva},
    };
    use std::{
        env,
        io::{self, BufRead, Read},
        path::Path,
    };
    let args: Vec<_> = env::args().skip(1).collect();
    let [pid, profile, session, card, options @ ..] = args.as_slice() else {
        return Err("Expected PID PROFILE SESSION STOCK_CARD; stdin lines are commands".into());
    };
    let decompiler = match options {
        [] => None,
        [flag, tool, work] if flag == "--retdec" => {
            Some(RetDec::open(Path::new(tool), Path::new(work))?)
        }
        _ => return Err("Expected optional --retdec TOOL OWNED_WORK_DIRECTORY".into()),
    };
    let (digest, rva) =
        frame_card(card).ok_or("Expected a sampled-frame module SHA-256 and RVA")?;
    let target = gatekit_game::Target::open(pid.parse()?, Path::new(profile))?;
    if target.renderer() != "dx11" || target.image_sha256() != digest {
        return Err("Card must identify the verified private DX11 primary image".into());
    }
    let creation = target.verify_loader_session(session)?;
    let mut input = io::stdin().lock();
    loop {
        let mut line = String::new();
        let count = (&mut input).take(8194).read_line(&mut line)?;
        if count == 0 {
            break;
        }
        if !line.ends_with('\n') {
            return Err("Incomplete or oversized command line".into());
        }
        let result = (|| -> Result<String, Box<dyn std::error::Error>> {
            let (module_rva, length, fresh) = match parse_command(&line)? {
                Command::Code { module_rva, length } => (module_rva, length, false),
                Command::Decompile { module_rva, length } => (module_rva, length, true),
                _ => return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "DX11 external image observer has no in-process command or capture authority",
                )
                .into()),
            };
            if selected_rva(card, module_rva) != Some(rva) {
                return Err("Code RVA differs from the selected frame".into());
            }
            let (observed, bytes) =
                target.read_primary_code(session, digest, rva, length.try_into()?)?;
            if creation != observed {
                return Err("DX11 session lifetime changed".into());
            }
            let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
            let mut report = format!(
                "schema=gatekit-external-code-observation-v1\nobservation=external-readonly-primary-text\nrenderer=dx11\nimage=bg3_dx11.exe\npid={}\nprocess_creation_filetime={creation}\nsession={session}\ncard={card}\nimage_sha256={digest}\nrva={rva:#x}\nlength={length}\nhex={hex}",
                target.pid()
            );
            if fresh {
                let tool = decompiler
                    .as_ref()
                    .ok_or("Supply --retdec TOOL OWNED_WORK_DIRECTORY")?;
                report.push('\n');
                report.push_str(&tool.render(rva, &bytes)?);
            }
            Ok(report)
        })();
        let outcome = match result {
            Ok(report) => {
                println!("{report}");
                RecordOutcome::Success
            }
            Err(error) => {
                println!(
                    "status=unavailable\nreason={}",
                    error.to_string().replace(['\r', '\n'], " ")
                );
                RecordOutcome::from_error(error.as_ref())
            }
        };
        println!("record_outcome={}\nrecord_complete=true", outcome.as_str());
    }
    Ok(())
}

#[cfg(not(all(windows, target_arch = "x86_64")))]
fn main() {
    eprintln!("The DX11 research observer requires Windows x64");
}
