//! A portal on 127.0.0.1 that answers as the eClinicalWorks portal does in
//! docs/api.md: the sign-in page, the key exchange, the sign-in post (it
//! decrypts `passwordPM` with the fixture's key and checks it), and a
//! signed-in page that only a session cookie reaches. Synthetic throughout.

#![allow(dead_code)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use aes::cipher::{block_padding::NoPadding, BlockDecryptMut, KeyIvInit};
use base64::Engine;

pub const USERNAME: &str = "alex-example";
pub const PASSWORD: &str = "synthetic pass 1";
/// The signed-in pages' CSRF token (`home.html`).
pub const CSRF: &str = "00000000-0000-0000-0000-0000000d0c5f";

fn fixture(name: &str) -> String {
    std::fs::read_to_string(format!("{}/tests/fixtures/portal/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

/// What happens while a request is being answered.
pub type Change = Box<dyn FnOnce() + Send>;

#[derive(Default)]
pub struct State {
    /// The session id the last good sign-in issued.
    pub session: Option<String>,
    /// Sign-in posts, good or bad.
    pub sign_ins: usize,
    /// Every request line, in order.
    pub requests: Vec<String>,
    pub meanwhile: Option<Change>,
    pub on_request: Option<(&'static str, Change)>,
    /// Requests whose path holds the first are answered this much later.
    pub slow: Option<(&'static str, std::time::Duration)>,
    /// The health record was asked for (`requestPHR.jsp`) on this session.
    pub requested: bool,
    /// The health record was built (`renderPHR.jsp`) after being asked for.
    pub rendered: bool,
    /// `requestPHR.jsp` answers `corrupt`: no health record data.
    pub no_record: bool,
    /// The next `renderPHR.jsp` ends the session instead of answering.
    pub end_on_render: bool,
    /// The first document file read ends the session, and every sign-in
    /// after it fails with a server error.
    pub end_on_file: bool,
    pub sign_in_broken: bool,
    /// A good sign-in lands on this page and not on the dashboard.
    pub lands: Option<&'static str>,
    /// The status the dashboard answers with, when it is not its page.
    pub dashboard_status: Option<&'static str>,
    /// The next `requestPHR.jsp` gives the session another id.
    pub rotate_session: bool,
    /// The portal takes the password and asks for a code: no session yet.
    pub asks_for_code: bool,
    /// The account's password now, when it is not [`PASSWORD`].
    pub password: Option<&'static str>,
    /// The portal says that the account is locked.
    pub locked: bool,
    /// Sign-in posts get no answer: the connection closes.
    pub no_answer: bool,
}

pub struct Mock {
    pub root: String,
    pub state: Arc<Mutex<State>>,
}

impl Mock {
    pub fn start() -> Mock {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(State::default()));
        let shared = state.clone();
        let counter = Arc::new(AtomicUsize::new(0));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let (shared, counter) = (shared.clone(), counter.clone());
                std::thread::spawn(move || handle(stream, &shared, &counter));
            }
        });
        Mock {
            root: format!("http://127.0.0.1:{port}/portal1"),
            state,
        }
    }

    /// End the current session, as the portal does after a while.
    pub fn expire(&self) {
        self.state.lock().unwrap().session = None;
    }

    pub fn sign_ins(&self) -> usize {
        self.state.lock().unwrap().sign_ins
    }

    pub fn end_on_render(&self) {
        self.state.lock().unwrap().end_on_render = true;
    }

    pub fn end_on_file(&self) {
        self.state.lock().unwrap().end_on_file = true;
    }

    pub fn no_record(&self) {
        self.state.lock().unwrap().no_record = true;
    }

    /// What another ecw does while the next request is being answered. It runs
    /// on the mock's thread, where a failed assertion fails no test: send what it
    /// found back.
    pub fn meanwhile(&self, change: impl FnOnce() + Send + 'static) {
        self.state.lock().unwrap().meanwhile = Some(Box::new(change));
    }

    /// [`meanwhile`](Self::meanwhile) for the next request to `path`.
    pub fn on_request(&self, path: &'static str, change: impl FnOnce() + Send + 'static) {
        self.state.lock().unwrap().on_request = Some((path, Box::new(change)));
    }

    pub fn requests(&self) -> Vec<String> {
        self.state.lock().unwrap().requests.clone()
    }
}

struct Request {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn cookie(&self, name: &str) -> Option<String> {
        self.header("cookie")?.split(';').find_map(|kv| {
            let (k, v) = kv.trim().split_once('=')?;
            (k == name).then(|| v.to_string())
        })
    }

    fn form(&self, name: &str) -> Option<String> {
        self.body.split('&').find_map(|kv| {
            let (k, v) = kv.split_once('=')?;
            (k == name).then(|| decode(v))
        })
    }
}

fn decode(v: &str) -> String {
    let v = v.replace('+', " ");
    let mut out = Vec::new();
    let b = v.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Some(x) = v.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(x);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap()
}

fn read_request(stream: &mut TcpStream) -> Option<Request> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();
    let mut headers = Vec::new();
    loop {
        let mut h = String::new();
        reader.read_line(&mut h).ok()?;
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    let len = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = vec![0; len];
    reader.read_exact(&mut body).ok()?;
    Some(Request {
        method,
        path,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

fn respond(stream: &mut TcpStream, status: &str, headers: &[(&str, String)], body: &str) {
    let mut out = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str("\r\n");
    out.push_str(body);
    let _ = stream.write_all(out.as_bytes());
}

fn handle(mut stream: TcpStream, state: &Mutex<State>, counter: &AtomicUsize) {
    let Some(req) = read_request(&mut stream) else { return };
    let meanwhile = state.lock().unwrap().meanwhile.take();
    if let Some(change) = meanwhile {
        change();
    }
    let due = {
        let mut s = state.lock().unwrap();
        s.on_request.take_if(|(path, _)| req.path.contains(*path))
    };
    if let Some((_, change)) = due {
        change();
    }
    let slow = state.lock().unwrap().slow;
    if let Some((_, by)) = slow.filter(|(path, _)| req.path.contains(path)) {
        std::thread::sleep(by);
    }
    state
        .lock()
        .unwrap()
        .requests
        .push(format!("{} {}", req.method, req.path));
    let html = ("Content-Type", "text/html;charset=UTF-8".to_string());
    match (req.method.as_str(), req.path.split('?').next().unwrap_or("")) {
        ("GET", "/portal1/jsp/100mp/login_otp.jsp") => {
            let pre = format!("PRE{}", counter.fetch_add(1, Ordering::Relaxed));
            respond(
                &mut stream,
                "200 OK",
                &[
                    html,
                    ("Set-Cookie", format!("JSESSIONID={pre}; Path=/portal1; HttpOnly")),
                ],
                &fixture("login.html"),
            );
        }
        ("POST", "/portal1/encreq") => {
            let ok = req.header("x-csrf-token") == Some("00000000-0000-0000-0000-00000000c5f0")
                && req.body == "action=getAesKeyForLogin"
                && req.cookie("JSESSIONID").is_some_and(|c| c.starts_with("PRE"));
            if ok {
                respond(&mut stream, "200 OK", &[], &fixture("encreq.json"));
            } else {
                respond(&mut stream, "403 Forbidden", &[], "");
            }
        }
        ("POST", "/portal1/jsp/100mp/login_otp.jsp") => {
            state.lock().unwrap().sign_ins += 1;
            if state.lock().unwrap().sign_in_broken {
                return respond(&mut stream, "500 Internal Server Error", &[], "");
            }
            let (password, locked, no_answer) = {
                let s = state.lock().unwrap();
                (s.password.unwrap_or(PASSWORD), s.locked, s.no_answer)
            };
            if no_answer {
                return;
            }
            let good = !locked
                && req.form("nact").as_deref() == Some("1")
                && req.form("token").as_deref() == Some("00000000-0000-0000-0000-000000aaaac3")
                && req.form("loginUser").as_deref() == Some(USERNAME)
                && req.form("passwordPM").is_some_and(|pm| decrypt(&pm) == password)
                && req.form("pwdStore").is_none();
            if good && state.lock().unwrap().asks_for_code {
                let step = "/portal1/jsp/jspnew/template.jsp?templateUrl=verifycode";
                return respond(&mut stream, "302 Found", &[("Location", step.to_string())], "");
            }
            if good {
                let session = format!("S{}", counter.fetch_add(1, Ordering::Relaxed));
                let lands = state.lock().unwrap().lands.unwrap_or("dashboard.jsp");
                {
                    let mut s = state.lock().unwrap();
                    s.session = Some(session.clone());
                    s.requested = false;
                    s.rendered = false;
                }
                respond(
                    &mut stream,
                    "302 Found",
                    &[
                        ("Location", format!("/portal1/jsp/jspnew/{lands}")),
                        ("Set-Cookie", format!("JSESSIONID={session}; Path=/portal1; HttpOnly")),
                    ],
                    "",
                );
            } else {
                respond(
                    &mut stream,
                    "302 Found",
                    &[(
                        "Location",
                        format!(
                            "/portal1/jsp/jspnew/template.jsp?templateUrl={}",
                            if locked { "locked" } else { "loginfailed" }
                        ),
                    )],
                    "",
                );
            }
        }
        ("POST", path) if path.starts_with("/portal1/jsp/jspnew/") => {
            let signed_in = {
                let s = state.lock().unwrap();
                s.session.is_some() && req.cookie("JSESSIONID") == s.session
            };
            if !signed_in {
                return respond(
                    &mut stream,
                    "302 Found",
                    &[("Location", "/portal1/jsp/100mp/login_otp.jsp".to_string())],
                    "",
                );
            }
            if req.header("x-csrf-token") != Some(CSRF) {
                return respond(&mut stream, "403 Forbidden", &[], "");
            }
            let mut s = state.lock().unwrap();
            match path {
                "/portal1/jsp/jspnew/requestPHR.jsp" if req.body == "q=PHR&fromDate=undefined&toDate=undefined" => {
                    s.requested = true;
                    let answer = if s.no_record { "corrupt" } else { "7" };
                    let mut headers = vec![html];
                    if std::mem::take(&mut s.rotate_session) {
                        let id = format!("S{}", counter.fetch_add(1, Ordering::Relaxed));
                        headers.push(("Set-Cookie", format!("JSESSIONID={id}; Path=/portal1; HttpOnly")));
                        s.session = Some(id);
                    }
                    drop(s);
                    respond(&mut stream, "200 OK", &headers, answer);
                }
                "/portal1/jsp/jspnew/renderPHR.jsp" if s.end_on_render => {
                    s.end_on_render = false;
                    s.session = None;
                    drop(s);
                    respond(
                        &mut stream,
                        "302 Found",
                        &[("Location", "/portal1/jsp/100mp/login_otp.jsp".to_string())],
                        "",
                    );
                }
                "/portal1/jsp/jspnew/renderPHR.jsp" if req.body == "fromDate=&toDate=" => {
                    s.rendered = s.requested;
                    drop(s);
                    respond(&mut stream, "200 OK", &[html], "<div>synthetic record view</div>");
                }
                "/portal1/jsp/jspnew/dmportalJson.jsp" if req.form("page").as_deref() == Some("1") => {
                    drop(s);
                    respond(&mut stream, "200 OK", &[html], &fixture("documents.json"));
                }
                "/portal1/jsp/jspnew/dmportalJson.jsp" if req.form("page").as_deref() == Some("2") => {
                    drop(s);
                    respond(&mut stream, "200 OK", &[html], &fixture("documents-2.json"));
                }
                _ => {
                    drop(s);
                    respond(&mut stream, "400 Bad Request", &[], "");
                }
            }
        }
        ("GET", "/portal1/jsp/jspnew/downloadPHR.jsp") => {
            let s = state.lock().unwrap();
            let signed_in = s.session.is_some() && req.cookie("JSESSIONID") == s.session;
            let body = if signed_in && s.rendered {
                fixture("ccda.xml")
            } else {
                String::new()
            };
            drop(s);
            let octet = ("Content-Type", "application/octet-stream".to_string());
            respond(&mut stream, "200 OK", &[octet], &body);
        }
        ("GET", "/portal1/ftpdataservlet") => {
            let mut s = state.lock().unwrap();
            let mut signed_in = s.session.is_some() && req.cookie("JSESSIONID") == s.session;
            if signed_in && s.end_on_file {
                s.end_on_file = false;
                s.session = None;
                s.sign_in_broken = true;
                signed_in = false;
            }
            drop(s);
            let query = req.path.split_once('?').map(|(_, q)| q).unwrap_or("");
            let has = |kv: &str| query.split('&').any(|p| p == kv);
            if !signed_in {
                respond(
                    &mut stream,
                    "302 Found",
                    &[("Location", "/portal1/jsp/100mp/login_otp.jsp".to_string())],
                    "",
                );
            } else if has("action=downloadDMPortal") && has("docid=101") && has("filename=s-101.pdf") {
                let octet = ("Content-Type", "application/octet-stream".to_string());
                respond(&mut stream, "200 OK", &[octet], "%PDF-1.4\n% synthetic\n%%EOF\n");
            } else if has("docid=103") {
                // A 200 that is an error page, under a PDF's name.
                respond(&mut stream, "200 OK", &[html], "<html><body>Error</body></html>");
            } else {
                respond(&mut stream, "500 Internal Server Error", &[], "");
            }
        }
        ("GET", "/portal1/jsp/jspnew/dashboard.jsp") if state.lock().unwrap().dashboard_status.is_some() => {
            let status = state.lock().unwrap().dashboard_status.unwrap();
            respond(&mut stream, status, &[html], "");
        }
        ("GET", "/portal1/jsp/jspnew/template.jsp") => {
            respond(
                &mut stream,
                "200 OK",
                &[html],
                "<html><body>Enter the code</body></html>",
            );
        }
        ("GET", path) if path.starts_with("/portal1/jsp/jspnew/") => {
            let session = state.lock().unwrap().session.clone();
            if session.is_some() && req.cookie("JSESSIONID") == session {
                respond(&mut stream, "200 OK", &[html], &fixture("home.html"));
            } else {
                respond(
                    &mut stream,
                    "302 Found",
                    &[("Location", "/portal1/jsp/100mp/login_otp.jsp".to_string())],
                    "",
                );
            }
        }
        _ => respond(&mut stream, "404 Not Found", &[], ""),
    }
}

/// `passwordPM` decrypted with the fixture's key, its space padding removed.
fn decrypt(pm: &str) -> String {
    let Ok(mut bytes) = base64::engine::general_purpose::STANDARD.decode(pm) else {
        return String::new();
    };
    let d = cbc::Decryptor::<aes::Aes128>::new(b"example-key-0001".into(), b"example-iv-00001".into());
    match d.decrypt_padded_mut::<NoPadding>(&mut bytes) {
        Ok(plain) => String::from_utf8_lossy(plain).trim_end_matches(' ').to_string(),
        Err(_) => String::new(),
    }
}
