//! Output processing cost of the VT engine. Run with
//! `cargo test --release -p ruserbox-terminal --test throughput -- --ignored --nocapture`.
use std::time::Instant;

use ruserbox_terminal::{Dimensions, Terminal};

#[test]
#[ignore = "measurement; prints numbers instead of asserting thresholds"]
fn measure_output_processing() {
    let mut plain = Vec::new();
    let mut colored = Vec::new();
    for line in 0..20_000u32 {
        plain.extend_from_slice(
            format!("{line:08} the quick brown fox jumps over the lazy dog 0123456789\r\n")
                .as_bytes(),
        );
        colored.extend_from_slice(
            format!(
                "\x1b[3{}m{line:08}\x1b[0m \x1b[1mbold\x1b[0m 漢字かな ─│┌┐ e\u{301} 🙂\r\n",
                line % 8
            )
            .as_bytes(),
        );
    }
    for (name, bytes) in [("ASCII", &plain), ("SGR+CJK+combining", &colored)] {
        let mut best = f64::MAX;
        for _ in 0..5 {
            let mut terminal = Terminal::new(Dimensions::new(50, 120).unwrap());
            let started = Instant::now();
            for chunk in bytes.chunks(4096) {
                terminal.feed(chunk, |_| {});
            }
            best = best.min(started.elapsed().as_secs_f64());
        }
        eprintln!(
            "{name}: {} bytes in {:.1} ms = {:.1} MiB/s (best of 5, 120x50, 4 KiB reads)",
            bytes.len(),
            best * 1e3,
            bytes.len() as f64 / best / 1048576.0
        );
    }
}
