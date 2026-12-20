//! Read-only inventory of installed v18 packages and an in-memory LZ4 benchmark.
use lz4_flex::block::{compress, decompress};
use std::{
    env,
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    time::Instant,
};

fn word(b: &[u8]) -> usize {
    u32::from_le_bytes(b[..4].try_into().unwrap()) as usize
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::path::PathBuf::from(env::args_os().nth(1).expect("Data directory"));
    let mut paths = fs::read_dir(&root)?
        .map(|e| e.map(|d| d.path()))
        .collect::<Result<Vec<_>, _>>()?;
    paths.sort();
    let mut samples = Vec::new();
    let mut flags = Vec::new();
    let mut solid = (0, 0u64, 0u64);
    let mut total = 0;
    let mut counts = [0u64; 16];
    let mut sizes = [0u64; 16];
    let mut raw = [0u64; 16];
    for path in paths {
        if path.extension().is_none_or(|e| e != "pak") {
            continue;
        }
        let name = path.file_stem().unwrap().to_string_lossy();
        if name
            .rsplit_once('_')
            .is_some_and(|(_, i)| i.parse::<u32>().is_ok())
        {
            continue;
        }
        let start = Instant::now();
        let mut file = File::open(&path)?;
        let mut h = [0; 40];
        file.read_exact(&mut h)?;
        assert_eq!(&h[..4], b"LSPK");
        assert_eq!(word(&h[4..]), 18);
        let off = u64::from_le_bytes(h[8..16].try_into()?);
        file.seek(SeekFrom::Start(off))?;
        let mut info = [0; 8];
        file.read_exact(&mut info)?;
        let n = word(&info);
        let len = word(&info[4..]);
        assert!(len < 256 << 20 && n < 2_000_000);
        let mut data = vec![0; len];
        file.read_exact(&mut data)?;
        let rows = decompress(&data, n * 272)?;
        assert_eq!(rows.len(), n * 272);
        let elapsed = start.elapsed().as_micros();
        let mut local = [0; 16];
        let mut deleted = 0;
        for row in rows.as_chunks::<272>().0 {
            let pos = u64::from_le_bytes(row[256..264].try_into()?) & 0xffff_ffff_ffff;
            if pos == 0xbeef_dead_beef {
                deleted += 1;
                continue;
            }
            let method = (row[263] & 15) as usize;
            let packed = word(&row[264..]);
            if h[20] & 4 != 0 {
                solid.0 += 1;
                solid.1 += packed as u64;
                solid.2 += word(&row[268..]) as u64;
                continue;
            }
            let key = std::str::from_utf8(
                &row[..row[..256].iter().position(|&c| c == 0).unwrap_or(256)],
            )?;
            if name == "Gustav"
                && key.starts_with("Public/")
                && key.contains("/Flags/")
                && key.ends_with(".lsf")
                && key
                    .split('/')
                    .all(|s| !s.is_empty() && s != ".." && !s.contains([':', '\\']))
            {
                flags.push(root.join(key));
            }
            let size = if method == 0 {
                packed
            } else {
                word(&row[268..])
            };
            local[method] += 1;
            counts[method] += 1;
            sizes[method] += packed as u64;
            raw[method] += size as u64;
            if method == 2
                && row[262] == 0
                && (4096..=4 << 20).contains(&size)
                && total + size <= 128 << 20
                && packed <= 8 << 20
            {
                file.seek(SeekFrom::Start(pos))?;
                let mut bytes = vec![0; packed];
                file.read_exact(&mut bytes)?;
                let plain = decompress(&bytes, size)?;
                assert_eq!(plain.len(), size);
                samples.push((bytes, plain));
                total += size;
            }
        }
        println!(
            "{name} parts={} flags={:x} rows={n} stored={} lz4={} del={deleted} index={len}+{} us={elapsed}",
            h[38],
            h[20],
            local[0],
            local[2],
            word(&h[16..]) - 8 - len
        );
    }
    println!("counts={counts:?} packed={sizes:?} raw={raw:?}");
    println!("solid count/packed/raw={solid:?}");
    // Measure only OS metadata probes. An immutable profile index could skip misses.
    for _ in 0..3 {
        let start = Instant::now();
        let mut misses = 0;
        for path in &flags {
            match fs::metadata(path) {
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => misses += 1,
                Err(e) => return Err(e.into()),
            }
        }
        println!(
            "Gustav flag probes={} misses={misses} us={}",
            flags.len(),
            start.elapsed().as_micros()
        );
    }
    println!("samples={} bytes={total}", samples.len());
    if samples.is_empty() {
        return Ok(());
    }
    for encode in [false, true] {
        for threads in [1, 4, 4, 1, 1, 4, 4, 1] {
            let start = Instant::now();
            let bytes = std::thread::scope(|s| {
                let data = &samples;
                let jobs = (0..threads)
                    .map(|i| {
                        s.spawn(move || {
                            data.iter()
                                .skip(i)
                                .step_by(threads)
                                .map(|(packed, plain)| {
                                    if encode {
                                        std::hint::black_box(compress(plain)).len()
                                    } else {
                                        let result = decompress(packed, plain.len()).unwrap();
                                        assert_eq!(&result, plain);
                                        result.len()
                                    }
                                })
                                .sum::<usize>()
                        })
                    })
                    .collect::<Vec<_>>();
                jobs.into_iter().map(|j| j.join().unwrap()).sum::<usize>()
            });
            println!(
                "encode={encode} workers={threads} bytes={bytes} us={}",
                start.elapsed().as_micros()
            );
        }
    }
    Ok(())
}
