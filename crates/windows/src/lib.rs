//! momodive's Windows backends, behind the traits of `momodive-core`.
//!
//! - capture: Windows.Graphics.Capture, one item per window of the target,
//!   composited on black; works while other windows cover them ([`frame`],
//!   `win::capture`).
//! - accessibility: UI Automation on those windows; password fields are never
//!   read ([`uia`], `win::ax`).
//! - input: UIA patterns for element lines and posted window messages for raw
//!   lines in background mode, never moving the pointer ([`background`]);
//!   SendInput in drive mode ([`keys`]).
//! - user monitor: low-level keyboard and mouse hooks while the agent works;
//!   Esc twice stops everything ([`hooks`], `win::monitor`).
//!
//! Everything that decides something is in the modules of this level and
//! testable without a desktop; `win` only calls the Windows APIs.
//!
//! Derived from `freefall-windows` of Freefall (MIT).

pub mod background;
pub mod frame;
pub mod hooks;
pub mod keys;
pub mod uia;
pub mod winlist;

#[cfg(windows)]
pub mod win;
