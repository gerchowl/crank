//! The host's Bluetooth radio, switched by check 11d (ADR-0002 §6.1.6) to drop the BLE link alone
//! for a gap the harness times itself: `blueutil --power 0|1` (nixpkgs `blueutil`, in the
//! devShell on macOS).
//!
//! [`Off`] is the only way a procedure turns the radio off, and it turns it back on when it is
//! dropped: on completion, on a guard's abort, on a panic (the procedure is caught and unwound)
//! and on SIGINT/SIGTERM/SIGHUP (the procedure future is dropped), so a run never leaves the
//! host's Bluetooth off. Only a SIGKILL or a power loss bypasses it; then `blueutil --power 1`
//! by hand (runbook).
use std::{path::PathBuf, process::Command};

/// The program check 11d switches the radio with.
pub const PROGRAM: &str = "blueutil";

/// A host Bluetooth radio the harness can switch.
pub trait Radio {
    /// Switch the radio on or off; the error, if the switch did not happen.
    ///
    /// # Errors
    ///
    /// Why the radio could not be switched.
    fn power(&self, on: bool) -> Result<(), String>;
}

/// `blueutil` at a known path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Blueutil(PathBuf);

impl Blueutil {
    /// `blueutil` from the directories of `path` (a `PATH` value); check 11d refuses to start
    /// without it.
    ///
    /// # Errors
    ///
    /// `blueutil not found …` when none holds it.
    pub fn find_in(path: Option<&std::ffi::OsStr>) -> Result<Self, String> {
        path.into_iter()
            .flat_map(std::env::split_paths)
            .map(|dir| dir.join(PROGRAM))
            .find(|p| p.is_file())
            .map(Self)
            .ok_or_else(|| {
                format!(
                    "{PROGRAM} not found on PATH: check 11d turns the host's Bluetooth off and on itself; run it from `nix develop` (the devShell has {PROGRAM}) or install nixpkgs {PROGRAM}"
                )
            })
    }

    /// `blueutil` at `program` (tests: a fake one).
    #[cfg(test)]
    pub fn at(program: &std::path::Path) -> Self {
        Self(program.to_path_buf())
    }
}

impl Radio for Blueutil {
    fn power(&self, on: bool) -> Result<(), String> {
        let state = if on { "1" } else { "0" };
        let out = Command::new(&self.0)
            .args(["--power", state])
            .output()
            .map_err(|e| format!("{} --power {state}: {e}", self.0.display()))?;
        if out.status.success() {
            Ok(())
        } else {
            Err(format!(
                "{} --power {state}: {}: {}",
                self.0.display(),
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            ))
        }
    }
}

/// The radio switched off; dropping it switches the radio on again.
pub struct Off<'a> {
    radio: &'a dyn Radio,
    restored: bool,
}

impl<'a> Off<'a> {
    /// Switch `radio` off. On an error the radio is switched on again before it is returned (a
    /// failed switch may still have taken effect).
    ///
    /// # Errors
    ///
    /// Why the radio could not be switched off.
    pub fn new(radio: &'a dyn Radio) -> Result<Self, String> {
        let off = Self {
            radio,
            restored: false,
        };
        radio.power(false)?;
        Ok(off)
    }

    /// Switch the radio on again now, with its error.
    ///
    /// # Errors
    ///
    /// Why the radio could not be switched on.
    pub fn restore(mut self) -> Result<(), String> {
        self.restored = true;
        self.radio.power(true)
    }
}

impl Drop for Off<'_> {
    fn drop(&mut self) {
        if !self.restored {
            // Nothing can report the error here (an unwinding panic, a dropped procedure); the
            // runbook's last line tells the operator what to do if the radio stays off.
            let _ = self.radio.power(true);
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::path::Path;

    /// A fake `blueutil` in `dir` that appends its arguments to `dir/calls` and exits `status`.
    pub fn fake(dir: &Path, status: u8) -> Blueutil {
        use std::os::unix::fs::PermissionsExt;
        let program = dir.join(PROGRAM);
        let log = dir.join("calls");
        std::fs::write(
            &program,
            format!(
                "#!/bin/sh\necho \"$*\" >> '{}'\nexit {status}\n",
                log.display()
            ),
        )
        .expect("write fake");
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        Blueutil::at(&program)
    }

    /// The fake's calls so far, one per line.
    pub fn calls(dir: &Path) -> Vec<String> {
        std::fs::read_to_string(dir.join("calls"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn it_is_found_on_path_or_refused_by_name() {
        let dir = tempfile::tempdir().expect("tmp");
        let empty = tempfile::tempdir().expect("tmp");
        let paths = std::env::join_paths([empty.path(), dir.path()]).expect("join");
        let missing = Blueutil::find_in(Some(&paths)).expect_err("none yet");
        assert!(
            missing.starts_with("blueutil not found on PATH"),
            "{missing}"
        );
        assert!(Blueutil::find_in(None).is_err());
        let b = fake(dir.path(), 0);
        assert_eq!(Blueutil::find_in(Some(&paths)), Ok(b));
    }

    #[test]
    fn it_runs_blueutil_power_and_reports_a_failure() {
        let dir = tempfile::tempdir().expect("tmp");
        let ok = fake(dir.path(), 0);
        assert_eq!(ok.power(false), Ok(()));
        assert_eq!(ok.power(true), Ok(()));
        assert_eq!(calls(dir.path()), ["--power 0", "--power 1"]);
        let bad = tempfile::tempdir().expect("tmp");
        let e = fake(bad.path(), 3).power(false).expect_err("exit 3");
        assert!(e.contains("--power 0") && e.contains('3'), "{e}");
        let gone = Blueutil::at(&bad.path().join("nothing")).power(true);
        assert!(gone.is_err());
    }

    #[test]
    fn the_radio_comes_back_on_restore_drop_panic_and_failed_switch() {
        let dir = tempfile::tempdir().expect("tmp");
        let b = fake(dir.path(), 0);
        Off::new(&b).expect("off").restore().expect("on");
        drop(Off::new(&b).expect("off"));
        let unwound = std::panic::catch_unwind(|| {
            let _off = Off::new(&b).expect("off");
            panic!("procedure panicked");
        });
        assert!(unwound.is_err());
        assert_eq!(
            calls(dir.path()),
            [
                "--power 0",
                "--power 1",
                "--power 0",
                "--power 1",
                "--power 0",
                "--power 1"
            ]
        );
        // A switch that fails may still have taken effect: the radio is switched on again.
        let bad = tempfile::tempdir().expect("tmp");
        let failing = fake(bad.path(), 1);
        assert!(Off::new(&failing).is_err());
        assert_eq!(calls(bad.path()), ["--power 0", "--power 1"]);
    }
}
