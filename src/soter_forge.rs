//! Root-owned switch for the Zygisk SOTER forge.
//!
//! The Zygisk payload runs inside `com.tencent.soter.soterserver` and asks this
//! one-byte state file through its root companion. Writing it here keeps the
//! switch, its permissions and the directory layout under one owner.

use std::{fs, io::Write, os::unix::fs::OpenOptionsExt, path::Path};

use pif_common::soter;

/// Current switch state as the canonical JSON the WebUI parses.
pub fn state_json() -> Result<String, String> {
    require_root()?;
    let enabled = soter::read().map_err(|error| error.to_string())?;
    Ok(format!("{{\"enabled\":{enabled}}}"))
}

/// Persist the switch and return the new state.
pub fn save(enabled: bool) -> Result<String, String> {
    require_root()?;
    let path = Path::new(soter::STATE_PATH);
    let parent = path.parent().ok_or_else(|| "SOTER state path has no parent".to_string())?;
    // Never create the data directory here: a directory made with the module
    // umask would fail the owner-only checks the identity store relies on.
    if !parent.is_dir() {
        return Err("SOTER data directory is missing".to_string());
    }
    let temporary = path.with_extension("conf.tmp");
    let _ = fs::remove_file(&temporary);
    let result = (|| -> std::io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&temporary)?;
        file.write_all(soter::canonical_bytes(enabled))?;
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        fs::File::open(parent)?.sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result.map_err(|error| error.to_string())?;
    state_json()
}

fn require_root() -> Result<(), String> {
    if unsafe { libc::geteuid() } != 0 {
        return Err("SOTER forge settings require root".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_root_callers_are_refused() {
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        assert!(state_json().is_err());
        assert!(save(true).is_err());
    }
}
