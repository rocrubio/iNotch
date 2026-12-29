//! Minimal HTTPS client on WinHTTP (part of Windows): no TLS stack or HTTP crate
//! in the binary. Calls block, so they run on worker threads.

use std::ffi::c_void;

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Networking::WinHttp::*;

/// A handle that is closed when dropped.
struct Handle(*mut c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn check(h: *mut c_void, what: &str) -> Result<Handle, String> {
    if h.is_null() {
        Err(format!(
            "{what} failed: {}",
            windows::core::Error::from_thread().message()
        ))
    } else {
        Ok(Handle(h))
    }
}

/// Sends a request to an `https://` URL and streams the response body to `on_data`
/// (return `false` to stop early). Returns the HTTP status code.
pub fn request(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    mut on_data: impl FnMut(&[u8]) -> bool,
) -> Result<u16, String> {
    let (secure, rest) = match url.strip_prefix("https://") {
        Some(rest) => (true, rest),
        None => (
            false,
            url.strip_prefix("http://").ok_or("only http(s) URLs are supported")?,
        ),
    };
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().map_err(|_| "bad port in URL")?),
        None => (
            authority,
            if secure {
                INTERNET_DEFAULT_HTTPS_PORT
            } else {
                INTERNET_DEFAULT_HTTP_PORT
            },
        ),
    };
    // Plain http only to this PC (a local model server); everything else is https.
    if !secure && !matches!(host, "localhost" | "127.0.0.1") {
        return Err("only https URLs are supported".into());
    }
    let agent = concat!("iNotch/", env!("CARGO_PKG_VERSION"));
    unsafe {
        let session = check(
            WinHttpOpen(
                &HSTRING::from(agent),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            ),
            "WinHttpOpen",
        )?;
        // Resolve, connect, send, receive (ms).
        let _ = WinHttpSetTimeouts(session.0, 10_000, 10_000, 15_000, 60_000);
        // No response compression: WinHTTP's built-in decompression made reads fail
        // (E_ABORT) with Open-Meteo, and the responses here are small or streamed.

        let connect = check(
            WinHttpConnect(session.0, &HSTRING::from(host), port, 0),
            "WinHttpConnect",
        )?;
        let request = check(
            WinHttpOpenRequest(
                connect.0,
                &HSTRING::from(method),
                &HSTRING::from(path),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                if secure {
                    WINHTTP_FLAG_SECURE
                } else {
                    WINHTTP_OPEN_REQUEST_FLAGS(0)
                },
            ),
            "WinHttpOpenRequest",
        )?;

        let header_text: String = headers.iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect();
        let header_wide: Vec<u16> = header_text.encode_utf16().collect();
        let body = body.unwrap_or(&[]);
        WinHttpSendRequest(
            request.0,
            (!header_wide.is_empty()).then_some(header_wide.as_slice()),
            (!body.is_empty()).then_some(body.as_ptr() as *const c_void),
            body.len() as u32,
            body.len() as u32,
            0,
        )
        .map_err(|e| step("send", e))?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(|e| step("receive", e))?;

        let mut status: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;
        let _ = WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut c_void),
            &mut size,
            std::ptr::null_mut(),
        );

        let mut buf = vec![0u8; 16 * 1024];
        loop {
            let mut read = 0u32;
            WinHttpReadData(request.0, buf.as_mut_ptr() as *mut c_void, buf.len() as u32, &mut read)
                .map_err(|e| step("read", e))?;
            if read == 0 || !on_data(&buf[..read as usize]) {
                break;
            }
        }
        Ok(status as u16)
    }
}

fn step(what: &str, e: windows::core::Error) -> String {
    // WinHTTP codes (12xxx) have no system message text.
    format!("{what} failed: 0x{:08X}", e.code().0)
}

/// GETs a URL and parses the JSON response.
pub fn get_json(url: &str) -> Result<serde_json::Value, String> {
    let mut body = Vec::new();
    let status = request("GET", url, &[("Accept", "application/json")], None, |chunk| {
        body.extend_from_slice(chunk);
        body.len() < 4 * 1024 * 1024
    })?;
    if status != 200 {
        return Err(format!("HTTP {status}"));
    }
    serde_json::from_slice(&body).map_err(|e| e.to_string())
}

/// Percent-encodes a query parameter value.
pub fn encode(value: &str) -> String {
    let mut out = String::new();
    for b in value.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}
