//! Opt-in scheduled refresh of expiring Keyboxes.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use kmr_common::consts::{KEYSTORE_GID, KEYSTORE_UID};
use kmr_common::runtime::{file_watch, fs::atomic_replace_preserving_metadata};
use serde::{Deserialize, Serialize};

use crate::config::DirectoryLock;

const STATE_PATH: &str = "/data/misc/keystore/omk/data/auto_keybox.json";
const MAX_BYTES: usize = 1024;
const CHECK_INTERVAL: Duration = Duration::from_secs(60 * 60);
const UPDATE_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct State {
    enabled: bool,
    #[serde(default)]
    generation: u64,
    #[serde(default)]
    last_attempt_at: u64,
}

#[derive(Serialize)]
pub(crate) struct Status {
    pub enabled: bool,
}

fn read_state(path: &Path) -> Result<State> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(State::default()),
        Err(error) => return Err(error).context("cannot inspect automatic Keybox update state"),
    };
    if !metadata.file_type().is_file() || metadata.len() > MAX_BYTES as u64 {
        bail!("automatic Keybox update state is not a regular file or is too large");
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    fs::File::open(path)?.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_BYTES {
        bail!("automatic Keybox update state is too large");
    }
    serde_json::from_slice(&bytes).context("invalid automatic Keybox update state")
}

fn write_state(path: &Path, state: &State) -> Result<()> {
    let bytes = serde_json::to_vec(state)?;
    if bytes.len() > MAX_BYTES {
        bail!("automatic Keybox update state is too large");
    }
    atomic_replace_preserving_metadata(path, &bytes, 0o600, KEYSTORE_UID, KEYSTORE_GID)
        .context("cannot save automatic Keybox update state")
}

pub(crate) fn status() -> Result<Status> {
    Ok(Status { enabled: read_state(Path::new(STATE_PATH))?.enabled })
}

pub(crate) fn set_enabled(enabled: bool) -> Result<Status> {
    if unsafe { libc::geteuid() } != 0 {
        bail!("automatic Keybox update requires root");
    }
    set_enabled_at_path(Path::new(STATE_PATH), enabled)
}

fn set_enabled_at_path(path: &Path, enabled: bool) -> Result<Status> {
    let parent = path.parent().context("automatic Keybox state has no parent")?;
    let _guard =
        DirectoryLock::acquire(parent).context("cannot lock automatic Keybox update state")?;
    let mut state = read_state(path)?;
    if state.enabled == enabled {
        return Ok(Status { enabled });
    }
    state.generation =
        state.generation.checked_add(1).context("automatic Keybox update generation exhausted")?;
    state.enabled = enabled;
    if enabled {
        state.last_attempt_at = 0;
    }
    write_state(path, &state)?;
    Ok(Status { enabled })
}

fn reserve_check(path: &Path, now: u64) -> Result<Option<u64>> {
    let parent = path.parent().context("automatic Keybox state has no parent")?;
    let _guard =
        DirectoryLock::acquire(parent).context("cannot lock automatic Keybox update state")?;
    let mut state = read_state(path)?;
    if !state.enabled
        || (state.last_attempt_at != 0
            && now.saturating_sub(state.last_attempt_at) < UPDATE_INTERVAL.as_secs())
    {
        return Ok(None);
    }
    state.last_attempt_at = now;
    let generation = state.generation;
    write_state(path, &state)?;
    Ok(Some(generation))
}

fn enabled_at_generation(path: &Path, generation: u64) -> Result<bool> {
    let state = read_state(path)?;
    Ok(state.enabled && state.generation == generation)
}

fn now_unix_seconds() -> Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("system clock is before the Unix epoch")?
        .as_secs())
}

fn keymint_path() -> PathBuf {
    let sibling = std::env::current_exe().ok().map(|path| path.with_file_name("keymint"));
    let abi = if cfg!(target_arch = "aarch64") { "arm64-v8a" } else { "x86_64" };
    let module = PathBuf::from(format!("/data/adb/modules/oh_my_keymint/libs/{abi}/keymint"));
    sibling.filter(|path| path.is_file()).unwrap_or(module)
}

fn run_update(path: &Path, generation: u64) -> Result<()> {
    if !enabled_at_generation(path, generation)? {
        return Ok(());
    }
    let mut child = Command::new(keymint_path())
        .arg("--webui-auto-update-keybox")
        .arg(generation.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("cannot start the Keybox update helper")?;
    let Some(stderr) = child.stderr.take() else {
        let _ = child.kill();
        let _ = child.wait();
        bail!("Keybox update helper has no stderr pipe");
    };
    let stderr_reader = std::thread::spawn(move || {
        let mut stderr = stderr;
        let mut output = Vec::new();
        let mut buffer = [0; 1024];
        loop {
            match stderr.read(&mut buffer) {
                Ok(0) => break,
                Ok(size) => {
                    let remaining = 8192usize.saturating_sub(output.len());
                    output.extend_from_slice(&buffer[..size.min(remaining)]);
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        String::from_utf8_lossy(&output).trim().to_string()
    });
    let started = std::time::Instant::now();
    loop {
        let status = match child.try_wait() {
            Ok(status) => status,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stderr_reader.join();
                return Err(error).context("cannot wait for the Keybox update helper");
            }
        };
        if let Some(status) = status {
            let stderr = stderr_reader.join().unwrap_or_default();
            if status.success() {
                return Ok(());
            }
            bail!("Keybox update helper exited with {status}: {stderr}");
        }
        match enabled_at_generation(path, generation) {
            Ok(true) => {}
            Ok(false) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stderr_reader.join();
                return Ok(());
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stderr_reader.join();
                return Err(error);
            }
        }
        if started.elapsed() >= COMMAND_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            let stderr = stderr_reader.join().unwrap_or_default();
            bail!("Keybox update helper timed out: {stderr}");
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn poll_at_path(path: &Path, now: u64, update: impl FnOnce(u64) -> Result<()>) -> Result<()> {
    if let Some(generation) = reserve_check(path, now)? {
        update(generation)?;
    }
    Ok(())
}

pub(crate) fn run_watcher() -> Result<()> {
    if unsafe { libc::geteuid() } != 0 {
        bail!("automatic Keybox update watcher requires root");
    }
    let parent_pid = unsafe { libc::getppid() };
    if parent_pid <= 1 {
        bail!("automatic Keybox update watcher has no parent");
    }
    if unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) } != 0 {
        return Err(io::Error::last_os_error()).context("cannot bind watcher lifetime to helper");
    }
    if unsafe { libc::getppid() } != parent_pid {
        return Ok(());
    }

    let (sender, receiver) = mpsc::sync_channel(1);
    let watcher_sender = sender.clone();
    if let Err(error) = file_watch::spawn_path_watcher(
        "omk-auto-keybox-events",
        PathBuf::from(STATE_PATH),
        false,
        move |_| {
            let _ = watcher_sender.try_send(());
        },
    ) {
        log::warn!("automatic Keybox update watcher unavailable: {error:#}");
    }

    let mut last_error = None;
    loop {
        let result = now_unix_seconds().and_then(|now| {
            poll_at_path(Path::new(STATE_PATH), now, |generation| {
                run_update(Path::new(STATE_PATH), generation)
            })
        });
        if let Err(error) = result {
            let message = format!("{error:#}");
            if last_error.as_ref() != Some(&message) {
                log::warn!("automatic Keybox update: {message}");
                last_error = Some(message);
            }
        } else {
            last_error = None;
        }
        let _ = receiver.recv_timeout(CHECK_INTERVAL);
        std::thread::sleep(Duration::from_millis(500));
        while receiver.try_recv().is_ok() {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestState(PathBuf);

    impl TestState {
        fn new() -> Self {
            let unique = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
            let directory = std::env::temp_dir()
                .join(format!("omk-auto-keybox-{}-{unique}", std::process::id()));
            fs::create_dir(&directory).unwrap();
            Self(directory.join("auto_keybox.json"))
        }
    }

    impl Drop for TestState {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(self.0.parent().unwrap());
        }
    }

    #[test]
    fn disabled_updates_never_run_and_enable_checks_immediately() {
        let state = TestState::new();
        let mut attempts = 0;
        poll_at_path(&state.0, 100, |_| {
            attempts += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(attempts, 0);
        set_enabled_at_path(&state.0, true).unwrap();
        poll_at_path(&state.0, 100, |_| {
            attempts += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(attempts, 1);
        poll_at_path(&state.0, 101, |_| {
            attempts += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(attempts, 1);
        poll_at_path(&state.0, 100 + UPDATE_INTERVAL.as_secs() - 1, |_| {
            attempts += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(attempts, 1);
        poll_at_path(&state.0, 100 + UPDATE_INTERVAL.as_secs(), |_| {
            attempts += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(attempts, 2);
    }

    #[test]
    fn disabling_invalidates_a_reserved_check() {
        let state = TestState::new();
        set_enabled_at_path(&state.0, true).unwrap();
        let generation = reserve_check(&state.0, 100).unwrap().unwrap();
        set_enabled_at_path(&state.0, false).unwrap();
        assert!(!enabled_at_generation(&state.0, generation).unwrap());
    }
}
