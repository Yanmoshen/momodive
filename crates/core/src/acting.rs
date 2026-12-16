//! One agent acts on this computer at a time. Follows Freefall's
//! `safety/acting.py`.
//!
//! A run that posts input (a task, or an `act` batch, outside dry-run) holds
//! an exclusive lock on a file at a fixed place of the user's. Another run
//! that would act while it is held refuses to start: Codex and Claude Code
//! each start a momodive of their own, and two agents typing into the same
//! screen fight over it. The lock belongs to the open file, so a run that
//! crashes or is killed lets go at once.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::PathBuf;

use crate::types::Mode;

pub const MESSAGE: &str = "Another momodive agent is acting on this computer. Stop it first (Esc twice, or its stop \
                           tool), then try again.";

/// The lock, held while this lives.
pub struct Acting {
    _file: File,
}

/// Fixed per user: no setting moves it.
fn path() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA").or_else(|| std::env::var_os("USERPROFILE"))?;
    Some(PathBuf::from(base).join("momodive").join("acting.lock"))
}

fn unavailable(why: &str) -> String {
    format!(
        "momodive cannot create its acting lock ({why}), so it will not act. Check that the APPDATA folder is \
         writable, then try again."
    )
}

/// Take the lock for a run in `mode`, or say why not. Dry-run posts nothing
/// and needs none.
pub fn hold(mode: Mode) -> Result<Option<Acting>, String> {
    if mode == Mode::DryRun {
        return Ok(None);
    }
    let path = path().ok_or_else(|| unavailable("no APPDATA folder"))?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| unavailable(&e.to_string()))?;
    }
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&path)
        .map_err(|e| unavailable(&e.to_string()))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(Acting { _file: file })),
        Err(TryLockError::WouldBlock) => Err(MESSAGE.into()),
        Err(TryLockError::Error(e)) => Err(unavailable(&e.to_string())),
    }
}
