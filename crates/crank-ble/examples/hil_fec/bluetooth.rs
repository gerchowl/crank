//! The host's Bluetooth radio, switched by check 11d (ADR-0002 §6.1.6) to drop the BLE link alone
//! for a gap the harness times itself: `blueutil --power 0|1` (nixpkgs `blueutil`, in the
//! devShell on macOS).
//!
//! [`Off`] is the only way a procedure turns the radio off, and it turns it back on when it is
//! dropped: on completion, on a guard's abort, on a panic (the procedure is caught and unwound)
//! and on SIGINT/SIGTERM/SIGHUP (the procedure future is dropped), so a run never leaves the
//! host's Bluetooth off. Only a SIGKILL or a power loss bypasses it; then `blueutil --power 1`
//! by hand (runbook).
//!
//! The procedure is async: it switches the radio with [`Radio::switch`], which runs a blocking
//! `blueutil` call on the blocking pool and waits between restore tries with a timer, so the
//! runtime (the guards, the capture) keeps running meanwhile. Only the drop of [`Off`] switches
//! the radio on synchronously, since a drop cannot wait: it blocks its thread for at most
//! [`RESTORE_TRIES`] × [`SWITCH_WAIT`] plus the pauses, and only on a path that ends the run.
use futures_util::future::LocalBoxFuture;
use std::{
    io::Read,
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// The program check 11d switches the radio with.
pub const PROGRAM: &str = "blueutil";
/// How long one `blueutil` call may take before it is killed and counts as failed: a hung
/// child must not hold the gap, the restore or the exit.
pub const SWITCH_WAIT: Duration = Duration::from_secs(5);
/// How often switching the radio back on is tried before the operator is told it is still off.
pub const RESTORE_TRIES: u32 = 3;
/// The pause between two of those tries.
pub const RESTORE_PAUSE: Duration = Duration::from_millis(500);
/// What the operator does when the radio could not be switched on again.
pub const STILL_OFF: &str = "Bluetooth is still OFF: run `blueutil --power 1` (from `nix develop` in the checkout) to switch it on";

/// A host Bluetooth radio the harness can switch.
pub trait Radio {
    /// Switch the radio on or off; the error, if the switch did not happen.
    ///
    /// # Errors
    ///
    /// Why the radio could not be switched.
    fn power(&self, on: bool) -> Result<(), String>;

    /// [`Radio::power`] for an async caller: it must not block the runtime's thread. The default
    /// calls `power` in place, for a radio that does not block (the simulator).
    fn switch(&self, on: bool) -> LocalBoxFuture<'_, Result<(), String>> {
        Box::pin(std::future::ready(self.power(on)))
    }

    /// Tell the operator `text` at once, whatever ends the run: stdout (the window) and stderr.
    fn alert(&self, text: &str) {
        use std::io::Write;
        let line = format!("ALERT: {text}");
        let _ = writeln!(std::io::stdout(), "{line}");
        let _ = std::io::stdout().flush();
        let _ = writeln!(std::io::stderr(), "{line}");
    }
}

/// `blueutil` at a known path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Blueutil {
    program: PathBuf,
    wait: Duration,
}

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
            .map(|program| Self {
                program,
                wait: SWITCH_WAIT,
            })
            .ok_or_else(|| {
                format!(
                    "{PROGRAM} not found on PATH: check 11d turns the host's Bluetooth off and on itself; run it from `nix develop` (the devShell has {PROGRAM}) or install nixpkgs {PROGRAM}"
                )
            })
    }

    /// `blueutil` at `program`, each call bounded by `wait` (tests: a fake one).
    #[cfg(test)]
    pub fn at(program: &std::path::Path, wait: Duration) -> Self {
        Self {
            program: program.to_path_buf(),
            wait,
        }
    }
}

impl Radio for Blueutil {
    fn power(&self, on: bool) -> Result<(), String> {
        let state = if on { "1" } else { "0" };
        let call = format!("{} --power {state}", self.program.display());
        let mut child = Command::new(&self.program)
            .args(["--power", state])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("{call}: {e}"))?;
        let deadline = Instant::now() + self.wait;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Ok(None) => {
                    // Our own child: stop it, so a hung call does not outlive the run.
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!(
                        "{call}: did not finish within {} ms",
                        self.wait.as_millis()
                    ));
                }
                Err(e) => return Err(format!("{call}: {e}")),
            }
        };
        if status.success() {
            return Ok(());
        }
        let mut stderr = String::new();
        if let Some(mut e) = child.stderr.take() {
            let _ = e.read_to_string(&mut stderr);
        }
        Err(format!("{call}: {status}: {}", stderr.trim()))
    }

    /// The same call, on the blocking pool: it polls a child process for up to its wait.
    fn switch(&self, on: bool) -> LocalBoxFuture<'_, Result<(), String>> {
        let blueutil = self.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || blueutil.power(on))
                .await
                .map_err(|e| format!("{PROGRAM} --power {}: {e}", u8::from(on)))?
        })
    }
}

/// Switch `radio` on, up to [`RESTORE_TRIES`] times [`RESTORE_PAUSE`] apart; on the last
/// failure the error starts with [`STILL_OFF`] and names every try's error. Blocking: only for
/// the drop of [`Off`].
fn switch_on(radio: &dyn Radio) -> Result<(), String> {
    let mut errors = Vec::new();
    for k in 0..RESTORE_TRIES {
        match radio.power(true) {
            Ok(()) => return Ok(()),
            Err(e) => errors.push(e),
        }
        if k + 1 < RESTORE_TRIES {
            std::thread::sleep(RESTORE_PAUSE);
        }
    }
    Err(still_off(&errors))
}

/// [`switch_on`] for an async caller: [`Radio::switch`], and a timer between the tries.
async fn switch_on_async(radio: &dyn Radio) -> Result<(), String> {
    let mut errors = Vec::new();
    for k in 0..RESTORE_TRIES {
        match radio.switch(true).await {
            Ok(()) => return Ok(()),
            Err(e) => errors.push(e),
        }
        if k + 1 < RESTORE_TRIES {
            tokio::time::sleep(RESTORE_PAUSE).await;
        }
    }
    Err(still_off(&errors))
}

/// The error of a radio that stayed off after every try.
fn still_off(errors: &[String]) -> String {
    format!(
        "{STILL_OFF} ({RESTORE_TRIES} tries failed: {})",
        errors.join("; ")
    )
}

/// The radio switched off; dropping it switches the radio on again.
pub struct Off<'a> {
    radio: &'a dyn Radio,
    restored: bool,
}

impl<'a> Off<'a> {
    /// Switch `radio` off. On an error the radio is switched on again ([`RESTORE_TRIES`] tries)
    /// before it is returned, since a failed switch may still have taken effect; if it stays
    /// off, the operator is alerted.
    ///
    /// # Errors
    ///
    /// Why the radio could not be switched off.
    pub async fn new(radio: &'a dyn Radio) -> Result<Self, String> {
        // Armed before the switch: dropped while it runs (a signal), the radio comes back on.
        let mut off = Self {
            radio,
            restored: false,
        };
        if let Err(e) = radio.switch(false).await {
            if let Err(still) = switch_on_async(radio).await {
                radio.alert(&still);
            }
            // Tried and reported: the drop has nothing left to do.
            off.restored = true;
            return Err(e);
        }
        Ok(off)
    }

    /// Switch the radio on again now ([`RESTORE_TRIES`] tries). Only a success counts as
    /// restored: on an error, or when this future is dropped before it ends, the drop that
    /// follows tries again and alerts the operator.
    ///
    /// # Errors
    ///
    /// [`STILL_OFF`] with every try's error.
    pub async fn restore(mut self) -> Result<(), String> {
        let on = switch_on_async(self.radio).await;
        self.restored = on.is_ok();
        on
    }
}

impl Drop for Off<'_> {
    fn drop(&mut self) {
        // The gap ended early (a guard's stop, a panic, a signal) or `restore` failed: try again,
        // and tell the operator at once if the radio stays off, since nothing else may report it.
        if !self.restored
            && let Err(e) = switch_on(self.radio)
        {
            self.radio.alert(&e);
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
        Blueutil::at(&program, SWITCH_WAIT)
    }

    /// A fake `blueutil` that logs like [`fake`], fails its first `fails` calls of `--power 1`,
    /// and with `hang` never returns from any call.
    pub fn fake_on(dir: &Path, fails: u32, hang: bool, wait: Duration) -> Blueutil {
        use std::os::unix::fs::PermissionsExt;
        let program = dir.join(PROGRAM);
        let (log, count) = (dir.join("calls"), dir.join("count"));
        let hang = if hang { "sleep 30\n" } else { "" };
        std::fs::write(
            &program,
            format!(
                "#!/bin/sh\necho \"$*\" >> '{log}'\n{hang}if [ \"$2\" = 1 ]; then\n  c=$(cat '{count}' 2>/dev/null || echo 0); c=$((c+1)); echo $c > '{count}'\n  [ $c -le {fails} ] && exit 1\nfi\nexit 0\n",
                log = log.display(),
                count = count.display()
            ),
        )
        .expect("write fake");
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        Blueutil::at(&program, wait)
    }

    /// A radio that records its alerts.
    struct Alerts(Blueutil, std::cell::RefCell<Vec<String>>);

    impl Radio for Alerts {
        fn power(&self, on: bool) -> Result<(), String> {
            self.0.power(on)
        }
        fn alert(&self, text: &str) {
            self.1.borrow_mut().push(text.to_string());
        }
    }

    #[tokio::test]
    async fn a_failed_switch_on_is_retried_and_counts_only_on_success() {
        let dir = tempfile::tempdir().expect("tmp");
        let b = fake_on(dir.path(), 2, false, SWITCH_WAIT);
        let radio = Alerts(b, std::cell::RefCell::default());
        Off::new(&radio)
            .await
            .expect("off")
            .restore()
            .await
            .expect("on at the third try");
        assert_eq!(
            calls(dir.path()),
            ["--power 0", "--power 1", "--power 1", "--power 1"]
        );
        assert!(radio.1.borrow().is_empty(), "restored: no alert");
    }

    #[tokio::test]
    async fn a_radio_that_stays_off_tells_the_operator_on_every_path() {
        // `restore` reports it, and the drop that follows tries again and alerts.
        let dir = tempfile::tempdir().expect("tmp");
        let radio = Alerts(
            fake_on(dir.path(), u32::MAX, false, SWITCH_WAIT),
            std::cell::RefCell::default(),
        );
        let e = Off::new(&radio)
            .await
            .expect("off")
            .restore()
            .await
            .expect_err("stays off");
        assert!(
            e.starts_with(STILL_OFF) && e.contains("3 tries failed"),
            "{e}"
        );
        assert_eq!(
            calls(dir.path()).len(),
            1 + 2 * 3,
            "{:?}",
            calls(dir.path())
        );
        assert_eq!(radio.1.borrow().len(), 1);
        // A dropped guard (a signal, a stop, a panic) alerts as well.
        let dir = tempfile::tempdir().expect("tmp");
        let radio = Alerts(
            fake_on(dir.path(), u32::MAX, false, SWITCH_WAIT),
            std::cell::RefCell::default(),
        );
        drop(Off::new(&radio).await.expect("off"));
        assert_eq!(
            calls(dir.path()),
            ["--power 0", "--power 1", "--power 1", "--power 1"]
        );
        let alerts = radio.1.borrow();
        assert!(
            alerts.len() == 1 && alerts[0].starts_with(STILL_OFF),
            "{alerts:?}"
        );
    }

    #[test]
    fn a_hung_blueutil_is_killed_and_counts_as_failed() {
        let dir = tempfile::tempdir().expect("tmp");
        let b = fake_on(dir.path(), 0, true, Duration::from_millis(200));
        let started = Instant::now();
        let e = b.power(true).expect_err("hung");
        assert!(e.contains("did not finish within 200 ms"), "{e}");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
    }

    /// Switching the radio does not block the runtime (#814): on a single-threaded runtime, a
    /// task that ticks every 10 ms keeps ticking while `blueutil` takes 150 ms per call, through
    /// the switch off, a failed switch on, the pause and the switch on that succeeds.
    #[tokio::test(flavor = "current_thread")]
    async fn switching_the_radio_never_blocks_the_runtime() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tmp");
        let program = dir.path().join(PROGRAM);
        let count = dir.path().join("count");
        std::fs::write(
            &program,
            format!(
                "#!/bin/sh\nsleep 0.15\nif [ \"$2\" = 1 ]; then\n  c=$(cat '{count}' 2>/dev/null || echo 0); c=$((c+1)); echo $c > '{count}'\n  [ $c -le 1 ] && exit 1\nfi\nexit 0\n",
                count = count.display()
            ),
        )
        .expect("write fake");
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let b = Blueutil::at(&program, SWITCH_WAIT);
        let ticks = std::rc::Rc::new(std::cell::Cell::new(0_u32));
        let local = tokio::task::LocalSet::new();
        let counter = ticks.clone();
        let ticker = local.spawn_local(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(10)).await;
                counter.set(counter.get() + 1);
            }
        });
        let started = Instant::now();
        local
            .run_until(async {
                let off = Off::new(&b).await.expect("off");
                let during_off = ticks.get();
                off.restore().await.expect("on at the second try");
                assert!(during_off >= 5, "{during_off} ticks during the switch off");
            })
            .await;
        ticker.abort();
        // Three calls of 150 ms and a 500 ms pause: about 950 ms, so about 95 ticks.
        let elapsed = started.elapsed();
        let expected = u32::try_from(elapsed.as_millis() / 10).expect("ms");
        assert!(
            ticks.get() >= expected / 2,
            "{} ticks in {elapsed:?}",
            ticks.get()
        );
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
        let gone = Blueutil::at(&bad.path().join("nothing"), SWITCH_WAIT).power(true);
        assert!(gone.is_err());
    }

    #[tokio::test]
    async fn the_radio_comes_back_on_restore_drop_panic_and_failed_switch() {
        use futures_util::FutureExt;
        let dir = tempfile::tempdir().expect("tmp");
        let b = fake(dir.path(), 0);
        Off::new(&b)
            .await
            .expect("off")
            .restore()
            .await
            .expect("on");
        drop(Off::new(&b).await.expect("off"));
        let unwound = std::panic::AssertUnwindSafe(async {
            let _off = Off::new(&b).await.expect("off");
            panic!("procedure panicked");
        })
        .catch_unwind()
        .await;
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
        // A switch off that fails may still have taken effect: the radio is switched on again.
        let bad = tempfile::tempdir().expect("tmp");
        let failing = fake(bad.path(), 1);
        assert!(Off::new(&failing).await.is_err());
        assert_eq!(
            calls(bad.path()),
            ["--power 0", "--power 1", "--power 1", "--power 1"],
            "every switch fails here, so the on is tried three times"
        );
    }
}
