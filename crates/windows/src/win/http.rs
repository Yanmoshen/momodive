//! HTTP through WinHTTP, so TLS, certificates and the system proxy are
//! Windows' own and momodive needs no HTTP library.

use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::OnceLock;

use momodive_core::model::Http;
use momodive_core::model::config::Url;
use windows::Win32::Networking::WinHttp::{
    ERROR_WINHTTP_CANNOT_CONNECT, ERROR_WINHTTP_CONNECTION_ERROR, ERROR_WINHTTP_NAME_NOT_RESOLVED,
    ERROR_WINHTTP_SECURE_FAILURE, ERROR_WINHTTP_TIMEOUT, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
    WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_DISABLE_AUTHENTICATION, WINHTTP_DISABLE_COOKIES, WINHTTP_DISABLE_REDIRECTS,
    WINHTTP_FLAG_SECURE, WINHTTP_OPEN_REQUEST_FLAGS, WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetOption, WinHttpSetTimeouts,
};
use windows::core::{Error, HSTRING, PCWSTR, w};

/// Milliseconds to resolve, connect, send, and wait for the next data.
const TIMEOUTS: [i32; 4] = [10_000, 10_000, 30_000, 60_000];
const READ: usize = 16 * 1024;

struct Handle(*mut c_void);

// SAFETY: WinHTTP handles may be used from any thread; a session is shared by
// several requests, every other handle stays on the thread that made it.
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}

impl Handle {
    fn new(h: *mut c_void) -> Result<Handle, String> {
        if h.is_null() {
            Err(explain(&Error::from_thread()))
        } else {
            Ok(Handle(h))
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: closed once; its children were closed before it.
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

/// What went wrong, in words. Nothing of the request is in it.
fn explain(e: &Error) -> String {
    // An HRESULT made from a Win32 code keeps it in the low half.
    let code = e.code().0 as u32 & 0xFFFF;
    match code {
        ERROR_WINHTTP_TIMEOUT => "the server did not answer in time".into(),
        ERROR_WINHTTP_NAME_NOT_RESOLVED => "the server's name was not found".into(),
        ERROR_WINHTTP_CANNOT_CONNECT => "could not connect to the server".into(),
        ERROR_WINHTTP_CONNECTION_ERROR => "the connection broke".into(),
        ERROR_WINHTTP_SECURE_FAILURE => "the server's certificate was not accepted".into(),
        _ => format!("network error {code}"),
    }
}

fn session(proxy: bool) -> Result<Handle, String> {
    let access = if proxy {
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY
    } else {
        WINHTTP_ACCESS_TYPE_NO_PROXY
    };
    let [resolve, connect, send, receive] = TIMEOUTS;
    // SAFETY: constant strings; the handle is checked before use.
    unsafe {
        let h = Handle::new(WinHttpOpen(w!("momodive"), access, PCWSTR::null(), PCWSTR::null(), 0))?;
        WinHttpSetTimeouts(h.0, resolve, connect, send, receive).map_err(|e| explain(&e))?;
        Ok(h)
    }
}

/// One session each for this computer and for the rest, so connections are
/// reused. A local model never goes through the proxy.
#[derive(Default)]
pub struct WinHttp {
    local: OnceLock<Result<Handle, String>>,
    remote: OnceLock<Result<Handle, String>>,
}

impl Http for WinHttp {
    fn post(
        &self,
        url: &Url,
        headers: &[(&str, String)],
        body: &[u8],
        on_data: &mut dyn FnMut(u16, &[u8]) -> bool,
    ) -> Result<u16, String> {
        self.request(w!("POST"), url, headers, body, on_data)
    }

    fn get(
        &self,
        url: &Url,
        headers: &[(&str, String)],
        on_data: &mut dyn FnMut(u16, &[u8]) -> bool,
    ) -> Result<u16, String> {
        self.request(w!("GET"), url, headers, &[], on_data)
    }
}

impl WinHttp {
    fn request(
        &self,
        method: PCWSTR,
        url: &Url,
        headers: &[(&str, String)],
        body: &[u8],
        on_data: &mut dyn FnMut(u16, &[u8]) -> bool,
    ) -> Result<u16, String> {
        let session = if url.loopback() {
            self.local.get_or_init(|| session(false))
        } else {
            self.remote.get_or_init(|| session(true))
        };
        let session = session.as_ref().map_err(Clone::clone)?;
        let fail = |e: Error| explain(&e);
        let length = u32::try_from(body.len()).map_err(|_| "the request is too large")?;
        let headers: Vec<u16> = headers
            .iter()
            .flat_map(|(k, v)| format!("{k}: {v}\r\n").encode_utf16().collect::<Vec<_>>())
            .collect();
        let secure = if url.secure {
            WINHTTP_FLAG_SECURE
        } else {
            WINHTTP_OPEN_REQUEST_FLAGS(0)
        };
        // A redirect would carry the key to another server.
        let off = (WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_REDIRECTS | WINHTTP_DISABLE_AUTHENTICATION).to_ne_bytes();
        // SAFETY: every handle is checked, and closed before its parent;
        // buffers outlive the synchronous calls that use them.
        unsafe {
            let connection = Handle::new(WinHttpConnect(session.0, &HSTRING::from(&url.host), url.port, 0))?;
            let request = Handle::new(WinHttpOpenRequest(
                connection.0,
                method,
                &HSTRING::from(&url.path),
                PCWSTR::null(),
                PCWSTR::null(),
                null(),
                secure,
            ))?;
            WinHttpSetOption(Some(request.0), WINHTTP_OPTION_DISABLE_FEATURE, Some(&off)).map_err(fail)?;
            let body = (!body.is_empty()).then(|| body.as_ptr().cast());
            WinHttpSendRequest(request.0, Some(&headers), body, length, length, 0).map_err(fail)?;
            WinHttpReceiveResponse(request.0, null_mut()).map_err(fail)?;
            let (mut status, mut size) = (0u32, size_of::<u32>() as u32);
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some((&raw mut status).cast()),
                &mut size,
                null_mut(),
            )
            .map_err(fail)?;
            let status = status as u16;
            let mut buf = vec![0u8; READ];
            loop {
                // Returns as soon as some data is there, so text is passed on
                // while the model is still writing.
                let (mut ready, mut read) = (0u32, 0u32);
                WinHttpQueryDataAvailable(request.0, &mut ready).map_err(fail)?;
                if ready == 0 {
                    return Ok(status);
                }
                let want = ready.min(READ as u32);
                WinHttpReadData(request.0, buf.as_mut_ptr().cast(), want, &mut read).map_err(fail)?;
                if read == 0 || !on_data(status, &buf[..read as usize]) {
                    return Ok(status);
                }
            }
        }
    }
}
