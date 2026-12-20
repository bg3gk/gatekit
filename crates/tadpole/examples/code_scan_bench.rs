//! Offline code-pattern benchmark. Never opens or modifies another process.
use gatekit_tadpole::analysis::{matches, pattern};
use std::{hint::black_box, time::Instant};
fn main() {
    let data = if let Some(path) = std::env::args_os().nth(1) {
        assert!(
            std::fs::metadata(&path).unwrap().len() <= 256 * 1024 * 1024,
            "benchmark file exceeds 256MiB"
        );
        std::fs::read(path).unwrap()
    } else {
        let mut bytes = vec![0x48; 64 * 1024 * 1024];
        for offset in (0..bytes.len() - 12).step_by(65537) {
            bytes[offset..offset + 12]
                .copy_from_slice(&[0x48, 0x8b, 0x05, 1, 2, 3, 4, 0x48, 0x85, 0xc0, 0x74, 5]);
        }
        bytes
    };
    let pattern_text = std::env::args()
        .nth(2)
        .unwrap_or_else(|| "48 8b 05 ?? ?? ?? ?? 48 85 c0 74 ??".into());
    let p = pattern(&pattern_text).unwrap();
    let anchor = p
        .iter()
        .enumerate()
        .find(|(_, (_, mask))| *mask == 255)
        .map(|(i, (byte, _))| (i, *byte))
        .expect("benchmark needs a concrete byte");
    let baseline = |bytes: &[u8]| {
        if bytes.len() < p.len() {
            return vec![];
        }
        memchr::memchr_iter(anchor.1, bytes)
            .filter_map(|hit| hit.checked_sub(anchor.0))
            .filter(|i| {
                *i <= bytes.len() - p.len()
                    && p.iter()
                        .enumerate()
                        .all(|(j, (v, m))| bytes[i + j] & m == *v)
            })
            .collect::<Vec<_>>()
    };
    let expected = baseline(&data);
    assert_eq!(matches(&data, &p, 1).unwrap(), expected);
    let iterations = 5;
    let before = Instant::now();
    for _ in 0..iterations {
        black_box(baseline(black_box(&data)));
    }
    let baseline_ms = before.elapsed().as_secs_f64() * 1000.;
    let before = Instant::now();
    for _ in 0..iterations {
        black_box(matches(black_box(&data), &p, 1).unwrap());
    }
    let current_ms = before.elapsed().as_secs_f64() * 1000.;
    println!(
        "{}",
        serde_json::json!({"pattern":pattern_text,"bytes":data.len(),"iterations":iterations,"matches":expected.len(),"baseline_ms":baseline_ms,"current_ms":current_ms,"speedup":baseline_ms/current_ms})
    );
}
