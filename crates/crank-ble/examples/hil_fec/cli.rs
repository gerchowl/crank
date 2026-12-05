//! Argument parsing and summary writing (offline; no hardware).
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
};

/// One HIL subcommand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Check {
    /// 30 s scan, advertisement inventory (#206 items 1, 6, 7).
    Scan,
    /// Resolve a remembered id without scanning (#206 item 3).
    Known,
    /// Idle notification pattern with no writes.
    Idle,
    /// Check 1: checksum variants.
    Check1,
    /// Check 2: message type × write-with/without-response.
    Check2,
    /// Check 3: page 70 → 71 semantics and endpoint values (raw).
    Check3,
    /// Check 3 calibration: end-to-end latency through the real driver.
    Latency,
    /// Check 4: pages 54/55/80/81.
    Check4,
    /// Check 3 extension: reply loss against request and control spacing.
    Spacing,
    /// Check 3 extension: page-16 suppression against the page-71 request's phase (#610).
    Phase,
    /// Redact a raw capture for committing.
    Redact,
    /// Reply accounting and stale-echo ages of a capture (offline).
    Analyse,
    /// Check 5: page 25 against Cycling Power 2A63 during a ride (rider).
    Check5,
    /// Check 6: ERG steps and cadence steps (rider).
    Check6,
    /// Check 7: target held without keep-alive (rider).
    Check7,
    /// Check 8: SIM grades and page 55 mass (rider).
    Check8,
    /// Check 9: low-cadence stall at 250 W ERG (rider).
    Check9,
    /// Check 10: a second central while connected (operator with a phone).
    Check10,
    /// Check 11a: unplug while pedalling (rider).
    Check11a,
    /// Check 11b: dropout, the unplugged stop, and the reconnect (rider).
    Check11b,
    /// Check 11c: the unplugged cold start, then the connect (rider).
    Check11c,
    /// Check 11d: BLE-only drops while pedalling (rider; switches the host's Bluetooth).
    Check11d,
    /// Check 11d across its runs: the `T_gap_max` decision of ADR-0002 §6.1.6 (offline).
    Decide11d,
    /// Check 12: ERG 200 W → `Free` release (rider).
    Check12,
    /// Handle reuse: adapter lookup or scan, per connect (#468, ADR-0002 §5.1.2).
    Reuse,
}

impl Check {
    const ALL: [(&'static str, Self); 25] = [
        ("scan", Self::Scan),
        ("known", Self::Known),
        ("idle", Self::Idle),
        ("check1", Self::Check1),
        ("check2", Self::Check2),
        ("check3", Self::Check3),
        ("latency", Self::Latency),
        ("check4", Self::Check4),
        ("spacing", Self::Spacing),
        ("phase", Self::Phase),
        ("redact", Self::Redact),
        ("analyse", Self::Analyse),
        ("check5", Self::Check5),
        ("check6", Self::Check6),
        ("check7", Self::Check7),
        ("check8", Self::Check8),
        ("check9", Self::Check9),
        ("check10", Self::Check10),
        ("check11a", Self::Check11a),
        ("check11b", Self::Check11b),
        ("check11c", Self::Check11c),
        ("check11d", Self::Check11d),
        ("decide11d", Self::Decide11d),
        ("check12", Self::Check12),
        ("reuse", Self::Reuse),
    ];
    /// The Part B control procedure behind this subcommand, if it is one.
    pub fn procedure(self) -> Option<crate::rider::Procedure> {
        use crate::rider::Procedure;
        match self {
            Self::Check5 => Some(Procedure::Check5),
            Self::Check6 => Some(Procedure::Check6),
            Self::Check7 => Some(Procedure::Check7),
            Self::Check8 => Some(Procedure::Check8),
            Self::Check9 => Some(Procedure::Check9),
            Self::Check10 => Some(Procedure::Check10),
            Self::Check11a => Some(Procedure::Check11a),
            Self::Check11b => Some(Procedure::Check11b),
            Self::Check11c => Some(Procedure::Check11c),
            Self::Check11d => Some(Procedure::Check11d),
            Self::Check12 => Some(Procedure::Check12),
            _ => None,
        }
    }
    /// Subcommand spelling.
    pub fn name(self) -> &'static str {
        Self::ALL
            .iter()
            .find(|(_, c)| *c == self)
            .map_or("?", |(n, _)| n)
    }
}

/// Parsed command line.
#[derive(Debug, PartialEq, Eq)]
pub struct Args {
    /// Subcommand.
    pub check: Check,
    /// Output directory for `<check>.fecap` and `<check>.json`.
    pub out: PathBuf,
    /// Scan duration in seconds.
    pub scan_secs: u64,
    /// Idle duration in seconds.
    pub idle_secs: u64,
    /// Platform id (`known`), capture path (`redact`, `analyse`), or check 11d's captures, comma
    /// separated (`decide11d`).
    pub target: Option<String>,
}

/// Usage text.
pub const USAGE: &str = "usage: hil_fec <scan|known|idle|check1|check2|check3|latency|check4|spacing|phase|redact|analyse|check5|check6|check7|check8|check9|check10|check11a|check11b|check11c|check11d|decide11d|check12|reuse> \
[--out DIR] [--scan-secs N] [--idle-secs N] [--target ID_OR_PATH]";

fn number(flag: &str, text: &str) -> Result<u64, String> {
    text.parse().map_err(|e| format!("{flag}: {e}"))
}

/// Parse arguments (without the program name).
pub fn parse<I: IntoIterator<Item = String>>(args: I, default_out: &Path) -> Result<Args, String> {
    let mut it = args.into_iter();
    let name = it.next().ok_or_else(|| USAGE.to_string())?;
    let check = Check::ALL
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, c)| *c)
        .ok_or_else(|| format!("unknown check {name:?}\n{USAGE}"))?;
    let mut out = Args {
        check,
        out: default_out.to_path_buf(),
        scan_secs: 30,
        idle_secs: 60,
        target: None,
    };
    while let Some(flag) = it.next() {
        let mut value = || it.next().ok_or_else(|| format!("{flag} needs a value"));
        match flag.as_str() {
            "--out" => out.out = PathBuf::from(value()?),
            "--scan-secs" => out.scan_secs = number(&flag, &value()?)?,
            "--idle-secs" => out.idle_secs = number(&flag, &value()?)?,
            "--target" => out.target = Some(value()?),
            other => return Err(format!("unknown flag {other:?}\n{USAGE}")),
        }
    }
    Ok(out)
}

/// Write `<check>.json` (pretty, trailing newline) into `dir`, creating it.
pub fn write_summary(dir: &Path, check: Check, summary: &Value) -> std::io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let path = dir.join(format!("{}.json", check.name()));
    let mut text = serde_json::to_string_pretty(summary).map_err(std::io::Error::other)?;
    text.push('\n');
    fs::write(&path, text)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn args(s: &[&str]) -> Vec<String> {
        s.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn parses_defaults_and_flags() {
        let a = parse(args(&["check1"]), Path::new("/o")).expect("parses");
        assert_eq!(
            (a.check, a.scan_secs, a.idle_secs, a.out.as_path()),
            (Check::Check1, 30, 60, Path::new("/o"))
        );
        let a = parse(
            args(&["idle", "--idle-secs", "5", "--out", "/x", "--target", "t"]),
            Path::new("/o"),
        )
        .expect("parses");
        assert_eq!(
            (a.idle_secs, a.out, a.target),
            (5, PathBuf::from("/x"), Some("t".into()))
        );
    }

    #[test]
    fn part_b_subcommands_map_to_their_procedures() {
        use crate::rider::Procedure;
        for (name, p) in [
            ("check5", Procedure::Check5),
            ("check6", Procedure::Check6),
            ("check7", Procedure::Check7),
            ("check8", Procedure::Check8),
            ("check9", Procedure::Check9),
            ("check10", Procedure::Check10),
            ("check11a", Procedure::Check11a),
            ("check11b", Procedure::Check11b),
            ("check11c", Procedure::Check11c),
            ("check11d", Procedure::Check11d),
            ("check12", Procedure::Check12),
        ] {
            let a = parse(args(&[name, "--out", "/x"]), Path::new("/o")).expect("parses");
            assert_eq!((a.check.name(), a.check.procedure()), (name, Some(p)));
        }
        assert_eq!(Check::Check3.procedure(), None);
    }

    #[test]
    fn rejects_bad_input() {
        let d = Path::new("/o");
        assert!(parse(args(&[]), d).is_err());
        assert!(parse(args(&["bogus"]), d).is_err());
        assert!(parse(args(&["scan", "--scan-secs"]), d).is_err());
        assert!(parse(args(&["scan", "--scan-secs", "x"]), d).is_err());
        assert!(parse(args(&["scan", "--nope", "1"]), d).is_err());
    }

    #[test]
    fn writes_summary_next_to_capture_name() {
        let dir = tempfile::tempdir().expect("tmp");
        let p = write_summary(&dir.path().join("sub"), Check::Check2, &json!({"ok": true}))
            .expect("writes");
        assert_eq!(p.file_name().and_then(|n| n.to_str()), Some("check2.json"));
        let back: Value =
            serde_json::from_str(&fs::read_to_string(p).expect("read")).expect("json");
        assert_eq!(back, json!({"ok": true}));
    }
}
