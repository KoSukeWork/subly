//! Loopback receiver for Google sign-in on desktop.
//!
//! Google's desktop client accepts only a loopback redirect (`http://127.0.0.1:<port>/`); Google
//! asks for a random free port. The browser lands here with `?code=…&state=gdrive`; the full
//! callback URL is handed to the UI through the same `deep-link:single-instance` event that
//! delivers `subly://` callbacks, so `App.vue` finishes the flow exactly as for a deep link.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use tauri::Emitter;

/// Each Connect starts a fresh receiver; older ones see a newer generation and stop.
static GENERATION: AtomicU64 = AtomicU64::new(0);
static LAST_PORT: Mutex<Option<u16>> = Mutex::new(None);

const DONE_PAGE: &str = "<!doctype html><meta charset=utf-8><title>Subly</title>\
<body style=\"font-family:system-ui;text-align:center;padding-top:4rem\">\
<h2>Signed in</h2><p>You can close this tab and return to Subly.</p></body>";

/// Starts the receiver on a random port and returns the redirect URI to put in the auth request.
pub(crate) fn start(app: tauri::AppHandle) -> Result<String, crate::errors::AppError> {
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .map_err(|e| crate::errors::AppError::from(format!("oauth loopback bind: {e}")))?;
    let port = listener
        .local_addr()
        .map_err(|e| crate::errors::AppError::from(format!("oauth loopback addr: {e}")))?
        .port();
    let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    // Wake the previous receiver (blocked in accept) so it notices it is stale and exits.
    if let Some(old) = LAST_PORT.lock().ok().and_then(|mut last| last.replace(port)) {
        let _ = TcpStream::connect(("127.0.0.1", old));
    }
    std::thread::spawn(move || {
        let current = || GENERATION.load(Ordering::SeqCst) == generation;
        if let Some(url) = wait_for_callback(&listener, current) {
            let _ = app.emit("deep-link:single-instance", vec![url]);
        }
    });
    Ok(format!("http://127.0.0.1:{port}/"))
}

/// Serves requests until one carries an OAuth `code` (or `error`); returns its full URL.
/// Other requests (favicon, probes) get 404 and the wait goes on, while `still_current()` holds.
pub(super) fn wait_for_callback(listener: &TcpListener, still_current: impl Fn() -> bool) -> Option<String> {
    let port = listener.local_addr().ok()?.port();
    for stream in listener.incoming() {
        if !still_current() {
            return None;
        }
        let Ok(mut stream) = stream else { continue };
        match callback_target(&stream) {
            Some(target) => {
                respond(&mut stream, "200 OK", DONE_PAGE);
                return Some(format!("http://127.0.0.1:{port}{target}"));
            }
            None => respond(&mut stream, "404 Not Found", ""),
        }
    }
    None
}

/// Request target (`/?code=…`) when the request line is a GET with `code` or `error` in the query.
fn callback_target(stream: &TcpStream) -> Option<String> {
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace();
    if parts.next()? != "GET" {
        return None;
    }
    let target = parts.next()?;
    let query = target.split_once('?')?.1;
    let has_param = query
        .split('&')
        .any(|kv| kv.starts_with("code=") || kv.starts_with("error="));
    has_param.then(|| target.to_string())
}

fn respond(stream: &mut TcpStream, status: &str, body: &str) {
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

#[cfg(test)]
mod tests {
    use super::wait_for_callback;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};

    fn get(port: u16, target: &str) -> String {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(s, "GET {target} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        out
    }

    #[test]
    fn returns_the_callback_url_and_ignores_other_requests() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let waiter = std::thread::spawn(move || wait_for_callback(&listener, || true));

        assert!(get(port, "/favicon.ico").starts_with("HTTP/1.1 404"));
        let page = get(port, "/?state=gdrive&code=4%2Fabc&scope=x");
        assert!(page.starts_with("HTTP/1.1 200") && page.contains("return to Subly"));

        let url = waiter.join().unwrap().unwrap();
        assert_eq!(url, format!("http://127.0.0.1:{port}/?state=gdrive&code=4%2Fabc&scope=x"));
    }

    /// A receiver from an abandoned sign-in stops at the next connection once it is stale.
    #[test]
    fn stale_receiver_stops_without_a_callback() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let stale = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = stale.clone();
        let waiter = std::thread::spawn(move || {
            wait_for_callback(&listener, move || !flag.load(std::sync::atomic::Ordering::SeqCst))
        });
        stale.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", port));
        assert_eq!(waiter.join().unwrap(), None);
    }
}
