use gatekit_qualification::trace_encoding::{RECORD_BYTES, Record, pack_raw, try_visit};
use std::{
    env,
    fs::File,
    io::{self, BufReader, BufWriter, Read},
};

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if let [verify, raw, packed] = args.as_slice()
        && verify == "--verify"
    {
        let mut raw = BufReader::new(File::open(raw)?);
        let archive = BufReader::new(File::open(packed)?);
        let mut count = 0u64;
        try_visit(archive, true, |decoded| {
            let mut bytes = [0; RECORD_BYTES];
            raw.read_exact(&mut bytes)?;
            if Record::from_bytes(&bytes) != decoded {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("Trace record {count} differs"),
                ));
            }
            count += 1;
            Ok(())
        })?;
        if raw.read(&mut [0; 1])? != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Raw trace has a longer record sequence",
            ));
        }
        println!("verified_records={count}");
        return Ok(());
    }
    let [input, output] = args.as_slice() else {
        return Err(io::Error::other(
            "Expected INPUT.bin NEW_OUTPUT.gkt or --verify INPUT.bin OUTPUT.gkt",
        ));
    };
    let input = File::open(input)?;
    let bytes = input.metadata()?.len();
    if bytes % RECORD_BYTES as u64 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Input ends with a partial trace record",
        ));
    }
    let output = File::create_new(output)?;
    let (count, packed) = pack_raw(BufReader::new(input), BufWriter::new(&output))?;
    output.sync_data()?;
    println!("records={count} raw_bytes={bytes} packed_bytes={packed}");
    Ok(())
}
