//! ADR-0011 §2.6's per-keystroke budget (#757): `parse_dsl_report` plus `serde_json`
//! serialising its answer, in release (`just bench-editor`), on a 500-item workout with nested
//! repeats and declarations, a 64 KiB and a 256 KiB text, each valid, valid with 3 unused
//! variables (3 Remove fixes to check, the hints' worst case), and invalid with 3 fix candidates
//! checked (an unknown variable glued to a rep range's `x`, near the end, so the main parse and
//! every check parse read the whole text). Budget: 4 ms at 500 items, 50 ms at 256 KiB.
//! Not a CI gate (shared runners make timing gates flaky); the deterministic bounds (3 check
//! parses, 64 KiB) are tests. Completion (`dsl_complete`) is #758 and is timed there.
use crank_domain::workout::{DslReport, parse_dsl_report};
use std::time::{Duration, Instant};

const FTP: f64 = 280.0;
/// Declarations every text starts with, all used.
const DECLS: &str =
    "$thr = 95%\n$on = 4m\n$rest = $on / 2\n$n = 3\n$lo = 3\n$hi = 10\n$hrv = 170\n$p = 5w\n";
/// Three more, unused: in a valid text three hints with a Remove fix each; in the invalid one,
/// with `$hi`, the four candidates of `$hix`, three of which are checked.
const MORE: &str = "$hia = 11\n$hib = 12\n$hic = 13\n";
/// One block of six items, nested repeats and variables among them.
const BLOCK: &str = "\"Warm-up\" 8m ramp 45%-auto\n$n x[+$p](\"On\" $on $thr, \"Off\" $rest 50%)\n2x(3x(30s 130%, 30s 50%), 2m 55% 90rpm)\nhr<130 2m..4m 50% !cap\n$lo..$hi x[hr>=$hrv, !last](1m 120%, 1m 50%)\n5m ramp auto-40%\n";
const VALID_TAIL: &str = "$lo..$hi x[hr>=170](1m 110%, 1m 50%)\n";
const INVALID_TAIL: &str = "$lo..$hix[hr>=170](1m 110%, 1m 50%)\n";

fn text(blocks: usize, min_bytes: usize, more: &str, tail: &str) -> String {
    let mut t = format!("{DECLS}{more}\n");
    let mut n = 0;
    while n < blocks || t.len() + tail.len() < min_bytes {
        t.push_str(BLOCK);
        n += 1;
    }
    t.push_str(tail);
    t
}

/// Medians of `runs` timings: the answer with its JSON, the answer alone; the JSON's size and
/// what the answer is.
fn time(text: &str, runs: usize) -> (Duration, Duration, usize, String) {
    let mut totals = Vec::with_capacity(runs);
    let mut reports = Vec::with_capacity(runs);
    let mut size = 0;
    let mut shape = String::new();
    for _ in 0..runs {
        let mut n = 0;
        let start = Instant::now();
        let report = parse_dsl_report(text, FTP, &mut || {
            n += 1;
            format!("dsl-{n}")
        });
        reports.push(start.elapsed());
        let json = serde_json::to_string(&report).expect("serialisable");
        totals.push(start.elapsed());
        size = json.len();
        shape = match &report {
            DslReport::Parsed { spans, hints, .. } => {
                let fixes: usize = hints.iter().map(|h| h.fixes.len()).sum();
                format!(
                    "parsed, {} nodes, {} hints, {fixes} fixes",
                    spans.len(),
                    hints.len()
                )
            }
            DslReport::Invalid { fixes, .. } => format!("invalid, {} fixes", fixes.len()),
        };
    }
    totals.sort();
    reports.sort();
    (totals[runs / 2], reports[runs / 2], size, shape)
}

fn main() {
    // 84 blocks of 6 items: 504 top-level items, the large realistic workout of §2.6.
    let sizes = [
        ("500 items", 84, 0, "4 ms"),
        ("64 KiB", 0, 64 * 1024 - 64, "-"),
        ("256 KiB", 0, 256 * 1024, "50 ms"),
    ];
    println!("| text | bytes | answer | answer + JSON | answer alone | JSON bytes | budget |");
    println!("|---|---|---|---|---|---|---|");
    for (name, blocks, bytes, budget) in sizes {
        for t in [
            text(blocks, bytes, "", VALID_TAIL),
            text(blocks, bytes, MORE, VALID_TAIL),
            text(blocks, bytes, MORE, INVALID_TAIL),
        ] {
            let (total, report, size, shape) = time(&t, 21);
            println!(
                "| {name} | {} | {shape} | {:.2} ms | {:.2} ms | {size} | {budget} |",
                t.len(),
                total.as_secs_f64() * 1e3,
                report.as_secs_f64() * 1e3
            );
        }
    }
}
