//! One-shot loopback redirect listener for desktop OAuth flows.
//!
//! Binds `http://127.0.0.1:{ephemeral_port}/callback`, accepts exactly one
//! authorization response, and validates the `state` parameter against the
//! value sent in the authorization request (CSRF protection). The SDKs pass
//! `state` through but do not validate it themselves; that is our job here.

use std::sync::mpsc;

use crate::CloudError;

pub struct LoopbackRedirect {
    port: u16,
    expected_state: String,
    receiver: mpsc::Receiver<Result<String, CloudError>>,
}

impl LoopbackRedirect {
    /// Bind an ephemeral loopback port and spawn the one-shot listener.
    pub fn start(expected_state: String) -> Result<Self, CloudError> {
        let server = tiny_http::Server::http("127.0.0.1:0")
            .map_err(|e| CloudError::Permanent(format!("cannot bind loopback listener: {e}")))?;
        let port = match server.server_addr() {
            tiny_http::ListenAddr::IP(addr) => addr.port(),
            _ => return Err(CloudError::Permanent("unexpected loopback address".into())),
        };
        let (tx, receiver) = mpsc::channel();
        let state = expected_state.clone();
        std::thread::spawn(move || {
            // Accept exactly one request, then shut down.
            if let Ok(request) = server.recv() {
                let result = handle_callback(request, &state);
                let _ = tx.send(result);
            }
        });
        Ok(Self { port, expected_state, receiver })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn redirect_uri(&self) -> String {
        format!("http://127.0.0.1:{}/callback", self.port)
    }

    pub fn expected_state(&self) -> &str {
        &self.expected_state
    }

    /// Block until the browser redirects back. Returns the authorization code.
    pub fn wait_for_code(self) -> Result<String, CloudError> {
        self.receiver
            .recv()
            .map_err(|_| CloudError::Auth("loopback listener closed without a callback".into()))?
    }
}

fn handle_callback(request: tiny_http::Request, expected_state: &str) -> Result<String, CloudError> {
    let url = request.url().to_string();
    let query = url.split_once('?').map(|(_, q)| q).unwrap_or("");
    let mut code = None;
    let mut state = None;
    let mut error = None;
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        match k.as_ref() {
            "code" => code = Some(v.into_owned()),
            "state" => state = Some(v.into_owned()),
            "error" => error = Some(v.into_owned()),
            _ => {}
        }
    }

    let response = tiny_http::Response::from_string(
        "<html><body><h3>Sign-in complete.</h3>You may close this window.</body></html>",
    )
    .with_header("Content-Type: text/html; charset=utf-8".parse::<tiny_http::Header>().unwrap());
    let _ = request.respond(response);

    if let Some(err) = error {
        return Err(CloudError::Auth(format!("provider returned error: {err}")));
    }
    // CSRF check: the state must match exactly what we sent.
    match state.as_deref() {
        Some(s) if s == expected_state => {}
        _ => return Err(CloudError::Auth("OAuth state mismatch (possible CSRF)".into())),
    }
    code.ok_or_else(|| CloudError::Auth("callback missing authorization code".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get(port: u16, query: &str) {
        use std::io::Write;
        if let Ok(mut stream) = std::net::TcpStream::connect(("127.0.0.1", port)) {
            let req = format!("GET /callback?{query} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
            let _ = stream.write_all(req.as_bytes());
            let _ = stream.flush();
            let mut buf = [0u8; 1024];
            let _ = std::io::Read::read(&mut stream, &mut buf);
        }
    }

    #[test]
    fn state_mismatch_is_rejected() {
        let redirect = LoopbackRedirect::start("expected-state".into()).unwrap();
        let port = redirect.port();
        std::thread::spawn(move || get(port, "code=abc&state=WRONG"));
        let result = redirect.wait_for_code();
        assert!(matches!(result, Err(CloudError::Auth(ref m)) if m.contains("state mismatch")));
    }

    #[test]
    fn matching_state_returns_code() {
        let redirect = LoopbackRedirect::start("expected-state".into()).unwrap();
        let port = redirect.port();
        assert!(redirect.redirect_uri().contains(&port.to_string()));
        std::thread::spawn(move || get(port, "code=the-code&state=expected-state"));
        assert_eq!(redirect.wait_for_code().unwrap(), "the-code");
    }
}
