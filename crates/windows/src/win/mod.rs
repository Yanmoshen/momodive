//! The real Windows backends. Compiled on Windows only; every decision they
//! make lives in the OS-neutral modules next to this one, tested on any OS.

pub mod ax;
pub mod capture;
pub mod http;
pub mod input;
pub mod jpeg;
pub mod monitor;
pub mod probe;

use std::sync::Arc;

use momodive_core::Service;
use momodive_core::backend::Backends;
use momodive_core::engine::Engine;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};

/// Once per process, on the thread that runs the engine: per-monitor DPI
/// awareness (every coordinate is a physical pixel) and a COM apartment.
pub fn init() -> Result<(), String> {
    // SAFETY: process-wide settings, called before any window or COM object.
    unsafe {
        // Fails when already set (by a manifest): fine either way.
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        if hr.is_err() {
            return Err(format!("COM: {}", windows::core::Error::from(hr)));
        }
    }
    Ok(())
}

/// Every backend, on the thread that called [`init`].
pub fn backends() -> Result<Backends, String> {
    Ok(Backends {
        capture: Box::new(capture::WinCapture::new()?),
        ax: Box::new(ax::WinAx::new()?),
        input: Box::new(input::WinInput::default()),
        user: Box::new(monitor::WinUser::default()),
        probe: Box::new(probe::WinProbe),
    })
}

/// momodive on this computer: what every front end starts with.
pub fn service() -> Service {
    Service::exclusive(
        || {
            init()?;
            Ok(Engine::new(backends()?))
        },
        Arc::new(http::WinHttp::default()),
    )
}
