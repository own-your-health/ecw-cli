//! The practice's eClinicalWorks patient portal, as its own pages talk to
//! it: the sign-in page, the key exchange its script makes, the sign-in
//! post, and reads on the session that gives (docs/api.md has every request
//! and the traps).
//!
//! Every request goes to the portal's own host, under its root
//! (`https://<host>/portal<N>`): a URL anywhere else is refused before it is
//! sent, so the session's cookies and the password never leave it.
//! Redirects are followed here, one hop at a time, and only on the portal.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use aes::cipher::{block_padding::NoPadding, BlockEncryptMut, KeyIvInit};
use base64::Engine;
use pk_cli_core::CliError;
use pk_cli_secrets::Secret;
use reqwest::blocking::Client as Http;
use reqwest::header::{HeaderMap, CONTENT_TYPE, COOKIE, LOCATION, SET_COOKIE};

use pk_cli_auth::password_guard::{Unsigned, Why};

/// What every request says it is. The portal serves its pages to a browser;
/// this names ecw beside that.
pub const USER_AGENT: &str = concat!("Mozilla/5.0 (compatible; ecw/", env!("CARGO_PKG_VERSION"), ")");

/// The longest body read into memory: a C-CDA or a scanned document.
pub const MAX_BODY: u64 = 64 * 1024 * 1024;

/// How many redirects one read follows.
const MAX_HOPS: usize = 6;

/// The sign-in page under the portal root.
pub const LOGIN_PAGE: &str = "/jsp/100mp/login_otp.jsp";

/// The page a sign-in lands on (docs/api.md, "Signing in", seen live). It is
/// what shows a session: the portal sends whoever has none to the sign-in page.
pub const DASHBOARD: &str = "/jsp/jspnew/dashboard.jsp";

/// The portal's key exchange: its sign-in script posts
/// `action=getAesKeyForLogin` here and encrypts the password with the key
/// and IV it answers.
pub const KEY_EXCHANGE: &str = "/encreq";

/// One answer from the portal.
#[derive(Debug)]
pub struct Answer {
    pub status: u16,
    /// The URL that answered, after redirects.
    pub url: String,
    pub content_type: Option<String>,
    pub body: Vec<u8>,
}

impl Answer {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// One answer as it came, before any redirect is followed.
struct Raw {
    status: u16,
    /// `Location`, resolved against the request's URL.
    location: Option<String>,
    content_type: Option<String>,
    body: Vec<u8>,
}

/// How a sign-in post was answered: where its redirect went.
#[derive(Debug, PartialEq, Eq)]
pub enum SignInOutcome {
    /// To somewhere other than a failure page.
    Accepted(String),
    /// `template.jsp?templateUrl=loginfailed`: the user name or password.
    Refused,
    /// `template.jsp?templateUrl=locked`: too many failed sign-ins.
    Locked,
    /// Back to the sign-in page, or an answer with no redirect.
    Unexpected(String),
}

/// Classify the sign-in post's answer by its status and `Location`.
pub fn sign_in_outcome(status: u16, location: Option<&str>) -> SignInOutcome {
    match location {
        Some(loc) if (300..400).contains(&status) => {
            let template = template_of(loc);
            match template.as_deref() {
                Some("loginfailed") => SignInOutcome::Refused,
                Some("locked") => SignInOutcome::Locked,
                _ if is_login_url(loc) => {
                    SignInOutcome::Unexpected(format!("redirected back to the sign-in page ({status})"))
                }
                _ => SignInOutcome::Accepted(loc.to_string()),
            }
        }
        _ => SignInOutcome::Unexpected(format!("answered {status} with no redirect")),
    }
}

/// The `templateUrl` of a `template.jsp?templateUrl=<name>` address.
fn template_of(url: &str) -> Option<String> {
    let q = url.split_once('?')?.1;
    q.split('&')
        .find_map(|kv| kv.strip_prefix("templateUrl="))
        .map(|v| v.to_ascii_lowercase())
}

/// Whether a URL is the portal's sign-in page.
pub fn is_login_url(url: &str) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or("");
    path.ends_with("/login_otp.jsp") || path.ends_with("/login.jsp") || path.ends_with("/100mp/")
}

/// Whether a page is the sign-in form: what a read on an ended session is
/// answered with.
pub fn is_login_page(html: &str) -> bool {
    html.contains("id=\"userCred\"") && html.contains("id=\"loginUser\"")
}

/// The values the sign-in page carries for its form and its scripts.
#[derive(Debug, PartialEq, Eq)]
pub struct LoginForm {
    /// The page's CSRF token (`<meta name="_csrf">`), sent as
    /// `X-CSRF-Token` on the key exchange.
    pub csrf: String,
    /// The form's hidden `token`.
    pub token: String,
    /// The form's hidden `sessionvalue`.
    pub sessionvalue: String,
}

/// Read the sign-in page's form values.
/// A signed-in page's CSRF token (`<meta name="_csrf">`), which its scripts
/// send as `X-CSRF-TOKEN` on every post.
pub fn csrf_of(html: &str) -> Option<String> {
    attr_after(html, "<meta name=\"_csrf\" content=\"").filter(|t| !t.is_empty())
}

pub fn login_form(html: &str) -> Option<LoginForm> {
    Some(LoginForm {
        csrf: attr_after(html, "<meta name=\"_csrf\" content=\"")?,
        token: hidden(html, "token")?,
        sessionvalue: hidden(html, "sessionvalue")?,
    })
}

fn hidden(html: &str, name: &str) -> Option<String> {
    attr_after(html, &format!("name=\"{name}\" id=\"{name}\" value=\""))
}

fn attr_after(html: &str, marker: &str) -> Option<String> {
    let at = html.find(marker)? + marker.len();
    let rest = &html[at..];
    Some(rest[..rest.find('"')?].to_string())
}

/// The sign-in key exchange's answer: a 16-character key and IV, which the
/// portal's script uses as their characters' bytes (CryptoJS
/// `enc.Latin1.parse`), whatever their names say.
pub fn login_key(json: &str) -> Result<([u8; 16], [u8; 16]), CliError> {
    let bad =
        || CliError::Upstream("the portal's sign-in key exchange answered in a shape this ecw does not read".into());
    let v: serde_json::Value = serde_json::from_str(json.trim()).map_err(|_| bad())?;
    let take = |k: &str| -> Result<[u8; 16], CliError> {
        let s = v[k].as_str().ok_or_else(bad)?;
        latin1(s).and_then(|b| <[u8; 16]>::try_from(b).ok()).ok_or_else(bad)
    };
    Ok((take("LoginAESKeyHex")?, take("LoginAESIVHex")?))
}

fn latin1(s: &str) -> Option<Vec<u8>> {
    s.chars().map(|c| u8::try_from(u32::from(c)).ok()).collect()
}

/// The password as the portal's script sends it: padded with spaces to a
/// multiple of 16 (a whole block more when it already is one), AES-128-CBC
/// without padding under the exchanged key, in base64.
///
/// The script pads by the string's length in UTF-16 units and encrypts its
/// UTF-8 bytes, so a password beyond ASCII would not fill whole blocks;
/// such a password is refused here rather than sent wrong.
pub fn encrypt_password(password: &str, key: &[u8; 16], iv: &[u8; 16]) -> Result<String, CliError> {
    if !password.is_ascii() {
        return Err(CliError::Usage(
            "this ecw signs in only with a password of ASCII characters; the portal's own sign-in script \
             mis-pads any other"
                .into(),
        ));
    }
    let mut plain = password.as_bytes().to_vec();
    let pad = 16 - plain.len() % 16;
    plain.extend(std::iter::repeat_n(b' ', pad));
    let cipher = cbc::Encryptor::<aes::Aes128>::new(key.into(), iv.into());
    let len = plain.len();
    let out = cipher
        .encrypt_padded_mut::<NoPadding>(&mut plain, len)
        .map_err(|_| CliError::Other("the password did not fill whole blocks".into()))?;
    Ok(base64::engine::general_purpose::STANDARD.encode(out))
}

/// The sign-in form's body, field for field as the page posts it.
pub fn login_body(form: &LoginForm, username: &str, password_pm: &str) -> String {
    let fields: [(&str, &str); 18] = [
        ("nact", "1"),
        ("token", &form.token),
        ("sessionvalue", &form.sessionvalue),
        ("password", ""),
        ("UNCEnabled", "false"),
        ("passwordPM", password_pm),
        // The page sends the browser's own zone; ecw sends UTC rather than
        // the machine's.
        ("timeZoneF", "UTC"),
        ("timeZoneCodeF", "UTC"),
        ("cellNo", "0"),
        ("homeNo", "0"),
        ("emailId", "0"),
        ("resendClickCount", "1"),
        ("invalidCodeClickCount", "1"),
        ("otpPhone", ""),
        ("loginUser", username),
        ("redirect", ""),
        ("experienceLoginDifficulty", "false"),
        ("incrementalLockActive", "false"),
    ];
    fields
        .iter()
        .map(|(k, v)| format!("{k}={}", form_encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// `application/x-www-form-urlencoded`, as a browser encodes a form.
pub fn form_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// The cookie jar: name to value, for the portal's host alone.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Jar(BTreeMap<String, String>);

impl Jar {
    /// A jar from a `Cookie` header as [`Jar::header`] wrote it.
    pub fn parse(header: &str) -> Jar {
        Jar(header
            .split(';')
            .filter_map(|kv| {
                let (k, v) = kv.trim().split_once('=')?;
                (!k.is_empty()).then(|| (k.to_string(), v.to_string()))
            })
            .collect())
    }

    /// Take a response's `Set-Cookie` headers: a cookie set empty, or with
    /// `Max-Age=0` or an `Expires` in 1970, is removed.
    pub fn take(&mut self, headers: &HeaderMap) {
        for v in headers.get_all(SET_COOKIE) {
            let Ok(s) = v.to_str() else { continue };
            self.take_one(s);
        }
    }

    pub fn take_one(&mut self, set_cookie: &str) {
        let mut parts = set_cookie.split(';');
        let Some((name, value)) = parts.next().and_then(|kv| kv.trim().split_once('=')) else {
            return;
        };
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        let gone = value.is_empty()
            || parts.any(|a| {
                let a = a.trim().to_ascii_lowercase();
                a == "max-age=0" || (a.starts_with("expires=") && a.contains("1970"))
            });
        if gone {
            self.0.remove(name);
        } else {
            self.0.insert(name.to_string(), value.trim().to_string());
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn header(&self) -> String {
        self.0
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ")
    }

    pub fn names(&self) -> Vec<&str> {
        self.0.keys().map(String::as_str).collect()
    }
}

/// A client of one portal.
pub struct Client {
    root: String,
    http: Http,
    pub jar: Jar,
    /// When every request has to be over, inside a renewal ([`Client::limit`]).
    until: Option<Instant>,
}

impl Client {
    /// A client of the portal at `root` (`https://<host>/portal<N>`, or a
    /// test server on this machine), with the cookies of a kept session.
    pub fn new(root: &str, jar: Jar) -> Result<Client, CliError> {
        let http = Http::builder()
            .user_agent(USER_AGENT)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(60))
            .connect_timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| CliError::Other(format!("building the HTTP client: {e}")))?;
        Ok(Client {
            root: root.trim_end_matches('/').to_string(),
            http,
            jar,
            until: None,
        })
    }

    pub fn root(&self) -> &str {
        &self.root
    }

    /// The URL of `path` under the root (leading /), or `path` itself when
    /// it is a URL on the portal.
    pub fn url(&self, path: &str) -> Result<String, CliError> {
        let url = if path.starts_with("https://") || path.starts_with("http://") {
            path.to_string()
        } else if path.starts_with('/') {
            format!("{}{}", self.root, path)
        } else {
            return Err(CliError::Usage(format!(
                "`{path}` is not a path under the portal (it needs a leading /)"
            )));
        };
        if !self.owns(&url) {
            return Err(CliError::Usage(format!(
                "`{url}` is not on the practice's portal ({}); ecw sends nothing anywhere else",
                self.root
            )));
        }
        Ok(url)
    }

    /// Whether `url` is under the root, on its scheme, host and port.
    pub fn owns(&self, url: &str) -> bool {
        let (Ok(u), Ok(r)) = (url::Url::parse(url), url::Url::parse(&self.root)) else {
            return false;
        };
        u.scheme() == r.scheme()
            && u.host_str() == r.host_str()
            && u.port_or_known_default() == r.port_or_known_default()
            && (u.path() == r.path() || u.path().starts_with(&format!("{}/", r.path().trim_end_matches('/'))))
    }

    /// One time limit for all requests from here on, or the usual one for each
    /// again. A renewal holds the lock, and has to be done before another run
    /// gives up waiting for it.
    pub fn limit(&mut self, limit: Option<Duration>) {
        self.until = limit.map(|l| Instant::now() + l);
    }

    /// One request, no redirect followed: the status, `Location` resolved
    /// against the URL, and the body.
    fn send(
        &mut self,
        method: reqwest::Method,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<String>,
    ) -> Result<Raw, CliError> {
        self.try_send(method, url, headers, body).map_err(|(_, e)| e)
    }

    /// [`send`](Self::send), and whether the request can have reached the portal.
    fn try_send(
        &mut self,
        method: reqwest::Method,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<String>,
    ) -> Result<Raw, (bool, CliError)> {
        if !self.owns(url) {
            return Err((
                false,
                CliError::Upstream(format!(
                    "the portal pointed to `{url}`, off the practice's portal; ecw does not follow it"
                )),
            ));
        }
        let mut req = self.http.request(method, url);
        if let Some(until) = self.until {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                let e = CliError::Upstream("the portal took too long to sign in again".into());
                return Err((false, e));
            }
            req = req.timeout(left);
        }
        if !self.jar.is_empty() {
            req = req.header(COOKIE, self.jar.header());
        }
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        if let Some(b) = body {
            req = req
                .header(CONTENT_TYPE, "application/x-www-form-urlencoded; charset=UTF-8")
                .body(b);
        }
        let resp = req.send().map_err(|e| {
            let sent = !(e.is_connect() || e.is_builder());
            (
                sent,
                CliError::Upstream(format!("could not reach the portal: {}", e.without_url())),
            )
        })?;
        let status = resp.status().as_u16();
        self.jar.take(resp.headers());
        let location = resp
            .headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|l| url::Url::parse(url).ok()?.join(l).ok())
            .map(|u| u.to_string());
        let content_type = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        if resp.content_length().is_some_and(|n| n > MAX_BODY) {
            let e = format!("the portal's answer is over {MAX_BODY} bytes");
            return Err((true, CliError::Upstream(e)));
        }
        let mut body = Vec::new();
        use std::io::Read;
        resp.take(MAX_BODY + 1)
            .read_to_end(&mut body)
            .map_err(|e| (true, CliError::Upstream(format!("reading the portal's answer: {e}"))))?;
        if body.len() as u64 > MAX_BODY {
            let e = format!("the portal's answer is over {MAX_BODY} bytes");
            return Err((true, CliError::Upstream(e)));
        }
        Ok(Raw {
            status,
            location,
            content_type,
            body,
        })
    }

    /// GET `url`, following the portal's redirects on the portal.
    pub fn get(&mut self, url: &str) -> Result<Answer, CliError> {
        let mut url = url.to_string();
        for _ in 0..=MAX_HOPS {
            let raw = self.send(reqwest::Method::GET, &url, &[], None)?;
            match raw.location {
                Some(next) if (300..400).contains(&raw.status) => url = next,
                _ => {
                    return Ok(Answer {
                        status: raw.status,
                        url,
                        content_type: raw.content_type,
                        body: raw.body,
                    })
                }
            }
        }
        Err(CliError::Upstream(format!(
            "the portal redirected more than {MAX_HOPS} times"
        )))
    }

    /// Sign in with the account's user name and password, as the sign-in
    /// page does: the page (its cookies and form values), the key exchange,
    /// the post, and the page its redirect leads to. That is the dashboard, or the
    /// dashboard is read after it: only that shows a session, and a portal that
    /// asks for a code, new terms or a new password lands elsewhere. The jar then
    /// holds the session. Returns that page's path
    /// under the portal's root, without its query. A failure says what it means
    /// for a stored password (docs/api.md, "Signing in").
    pub fn sign_in(&mut self, username: &Secret, password: &Secret) -> Result<String, Unsigned> {
        let (form, pm) = self.sign_in_form(password).map_err(Unsigned::untried)?;
        let unknown = |e| Unsigned::because(Why::OutcomeUnknown, e);
        let login_url = self.url(LOGIN_PAGE).map_err(Unsigned::untried)?;
        let referer = login_url.clone();
        let Raw { status, location, .. } = self
            .try_send(
                reqwest::Method::POST,
                &login_url,
                &[("Referer", &referer)],
                Some(login_body(&form, username.expose(), &pm)),
            )
            .map_err(|(sent, e)| if sent { unknown(e) } else { Unsigned::untried(e) })?;
        match sign_in_outcome(status, location.as_deref()) {
            SignInOutcome::Accepted(next) => {
                let landed = self.get(&next).map_err(unknown)?;
                if Client::signed_out(&landed) {
                    return Err(unknown(CliError::Auth(
                        "the portal answered the sign-in with its sign-in page again".into(),
                    )));
                }
                let at = self.path_of(&landed.url);
                if at == DASHBOARD && landed.status == 200 {
                    return Ok(at);
                }
                let dashboard = self.url(DASHBOARD).map_err(unknown)?;
                let shown = self.get(&dashboard).map_err(unknown)?;
                if shown.status == 429 || shown.status >= 500 {
                    return Err(unknown(CliError::Upstream(format!(
                        "the portal answered {} for the page that shows a session",
                        shown.status
                    ))));
                }
                if shown.status != 200 || Client::signed_out(&shown) || self.path_of(&shown.url) != DASHBOARD {
                    return Err(Unsigned::because(
                        Why::NeedsPerson,
                        CliError::Auth(format!(
                            "the portal took the password and asks for another step before it signs in (its page {at})"
                        ))
                        .because(Why::NeedsPerson.reason())
                        .with_remedy(
                            "sign in on the portal's own page and finish what it asks. Once it asks for nothing more, \
                             `ecw auth login --overwrite` with the profile and practice. If it asks for a code each \
                             time, turn that off there first, or read the account on that page",
                        ),
                    ));
                }
                Ok(at)
            }
            SignInOutcome::Refused => Err(Unsigned::because(
                Why::Refused,
                CliError::Auth("the portal did not accept the user name or password".into())
                    .because(Why::Refused.reason())
                    .with_remedy(
                        "check them on the portal's own sign-in page before trying again: repeated failures lock the \
                     account",
                    ),
            )),
            SignInOutcome::Locked => Err(Unsigned::because(
                Why::Locked,
                CliError::Auth("the portal says the account is locked after too many failed sign-ins".into())
                    .because(Why::Locked.reason())
                    .with_remedy(
                        "unlock it on the portal's own sign-in page (Trouble logging in?) or by calling the practice",
                    ),
            )),
            SignInOutcome::Unexpected(why) => {
                let e = CliError::Upstream(format!("the portal's sign-in {why}"));
                // A rate limit or a server error judged nothing.
                Err(if status == 429 || status >= 500 {
                    Unsigned::untried(e)
                } else {
                    unknown(e)
                })
            }
        }
    }

    /// The first two steps of a sign-in: the page's form values, and the
    /// password under the key the portal gives for it. Nothing of the password
    /// is sent.
    fn sign_in_form(&mut self, password: &Secret) -> Result<(LoginForm, String), CliError> {
        self.jar = Jar::default();
        let page = self.get(&self.url(LOGIN_PAGE)?)?;
        if page.status != 200 {
            return Err(CliError::Upstream(format!(
                "the portal's sign-in page answered {}",
                page.status
            )));
        }
        let form = login_form(&page.text()).ok_or_else(|| {
            CliError::Upstream("the portal's sign-in page is not the shape this ecw reads".into())
                .with_remedy("docs/api.md, \"Signing in\", has the page this ecw expects")
        })?;

        let key_url = self.url(KEY_EXCHANGE)?;
        let Raw { status, body, .. } = self.send(
            reqwest::Method::POST,
            &key_url,
            &[("X-CSRF-Token", &form.csrf), ("X-Requested-With", "XMLHttpRequest")],
            Some("action=getAesKeyForLogin".into()),
        )?;
        if status != 200 {
            return Err(CliError::Upstream(format!(
                "the portal's sign-in key exchange answered {status}"
            )));
        }
        let (key, iv) = login_key(&String::from_utf8_lossy(&body))?;
        Ok((form, encrypt_password(password.expose(), &key, &iv)?))
    }

    /// POST a form to `url` as the portal's own scripts do (jQuery with the
    /// page's CSRF token), following a redirect on the portal. Used only for
    /// the reads the portal makes a post: rendering the health record and
    /// listing documents.
    pub fn post_form(&mut self, url: &str, csrf: &str, body: String) -> Result<Answer, CliError> {
        let raw = self.send(
            reqwest::Method::POST,
            url,
            &[
                ("X-CSRF-TOKEN", csrf),
                ("X-Requested-With", "XMLHttpRequest"),
                ("Referer", url),
            ],
            Some(body),
        )?;
        match raw.location {
            Some(next) if (300..400).contains(&raw.status) => self.get(&next),
            _ => Ok(Answer {
                status: raw.status,
                url: url.to_string(),
                content_type: raw.content_type,
                body: raw.body,
            }),
        }
    }

    /// `url`'s path under the portal's root, without its query: what is
    /// stored as a sign-in's home page.
    pub fn path_of(&self, url: &str) -> String {
        let path = url::Url::parse(url).map(|u| u.path().to_string()).unwrap_or_default();
        let root = url::Url::parse(&self.root)
            .map(|u| u.path().trim_end_matches('/').to_string())
            .unwrap_or_default();
        match path.strip_prefix(&root) {
            Some(rest) if rest.starts_with('/') => rest.to_string(),
            _ => path,
        }
    }

    /// Whether an answer says the session has ended: the sign-in page, or a
    /// redirect that led to it.
    pub fn signed_out(a: &Answer) -> bool {
        is_login_url(&a.url)
            || (a.content_type.as_deref().is_none_or(|c| c.contains("html")) && is_login_page(&a.text()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Being offline judges no password: a connection that did not open sent
    /// nothing, and one that closed without an answer may have.
    #[test]
    fn a_request_is_sent_only_over_a_connection() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let root = format!("http://{}", listener.local_addr().unwrap());
        let mut client = Client::new(&root, Jar::default()).unwrap();
        let url = format!("{root}/");
        let mut post = || client.try_send(reqwest::Method::POST, &url, &[], Some("{}".into()));
        let server = std::thread::spawn(move || drop(listener.accept().unwrap()));
        assert!(post().err().unwrap().0);
        server.join().unwrap();
        // The listener went with the thread.
        assert!(!post().err().unwrap().0);
    }

    #[test]
    fn the_password_is_encrypted_as_the_page_does() {
        // The known answer is openssl's for the same input, invented key and
        // IV: `printf 'hunter2         ' | openssl enc -aes-128-cbc -K
        // <hex of key> -iv <hex of iv> -nopad -nosalt | base64`.
        let key = *b"example-key-0001";
        let iv = *b"example-iv-00001";
        assert_eq!(
            encrypt_password("hunter2", &key, &iv).unwrap(),
            "49+/x7rM92euzVdmgYh6YQ=="
        );
        // Exactly 16 characters gains a whole block of spaces.
        let full = encrypt_password("sixteen-chars-pw", &key, &iv).unwrap();
        assert_eq!(
            base64::engine::general_purpose::STANDARD.decode(full).unwrap().len(),
            32
        );
        assert_eq!(encrypt_password("pässword", &key, &iv).err().unwrap().exit_code(), 2);
    }

    #[test]
    fn the_key_exchange_is_read_as_bytes() {
        let (k, iv) = login_key(r#"{"LoginAESKeyHex":"example-key-0001","LoginAESIVHex":"example-iv-00001"}"#).unwrap();
        assert_eq!(&k, b"example-key-0001");
        assert_eq!(&iv, b"example-iv-00001");
        assert!(login_key(r#"{"LoginAESKeyHex":"short","LoginAESIVHex":"example-iv-00001"}"#).is_err());
        assert!(login_key("<html>").is_err());
    }

    #[test]
    fn the_sign_in_redirect_says_what_happened() {
        let base = "https://example.ecwcloud.com/portal1/jsp";
        assert_eq!(
            sign_in_outcome(
                302,
                Some(&format!("{base}/jspnew/template.jsp?templateUrl=loginfailed"))
            ),
            SignInOutcome::Refused
        );
        assert_eq!(
            sign_in_outcome(302, Some(&format!("{base}/jspnew/template.jsp?templateUrl=locked"))),
            SignInOutcome::Locked
        );
        assert!(matches!(
            sign_in_outcome(302, Some(&format!("{base}/100mp/login_otp.jsp"))),
            SignInOutcome::Unexpected(_)
        ));
        assert!(matches!(sign_in_outcome(200, None), SignInOutcome::Unexpected(_)));
        assert_eq!(
            sign_in_outcome(302, Some(&format!("{base}/jspnew/home.jsp"))),
            SignInOutcome::Accepted(format!("{base}/jspnew/home.jsp"))
        );
    }

    #[test]
    fn the_form_is_read_and_posted_field_for_field() {
        let html = r#"<meta name="_csrf" content="csrf-1"/>
            <input type="hidden" name="token" id="token" value="tok-1"/>
            <input type="hidden" name="sessionvalue" id="sessionvalue" value="sv-1"/>"#;
        let form = login_form(html).unwrap();
        assert_eq!(
            form,
            LoginForm {
                csrf: "csrf-1".into(),
                token: "tok-1".into(),
                sessionvalue: "sv-1".into()
            }
        );
        let body = login_body(&form, "a user+1", "ab/c=");
        assert!(
            body.starts_with("nact=1&token=tok-1&sessionvalue=sv-1&password=&"),
            "{body}"
        );
        assert!(body.contains("&passwordPM=ab%2Fc%3D&"), "{body}");
        assert!(body.contains("&loginUser=a+user%2B1&"), "{body}");
        assert!(login_form("<html></html>").is_none());
    }

    #[test]
    fn the_jar_keeps_and_drops_cookies() {
        let mut jar = Jar::default();
        jar.take_one("JSESSIONID=abc; Path=/portal1; Secure; HttpOnly");
        jar.take_one("logintoken=t1; Path=/");
        jar.take_one("logintoken=t2; Path=/");
        assert_eq!(jar.header(), "JSESSIONID=abc; logintoken=t2");
        jar.take_one("logintoken=; Max-Age=0");
        jar.take_one("JSESSIONID=x; Expires=Thu, 01 Jan 1970 00:00:00 GMT");
        assert!(jar.is_empty());
        assert_eq!(Jar::parse("a=1; b=2=3").header(), "a=1; b=2=3");
    }

    #[test]
    fn the_client_sends_only_to_its_portal() {
        let c = Client::new("https://example.ecwcloud.com/portal1", Jar::default()).unwrap();
        assert_eq!(
            c.url("/jsp/x.jsp").unwrap(),
            "https://example.ecwcloud.com/portal1/jsp/x.jsp"
        );
        assert!(c.url("https://example.ecwcloud.com/portal1/jsp/x.jsp").is_ok());
        for bad in [
            "jsp/x.jsp",
            "https://example.ecwcloud.com/portal2/x",
            "https://other.example/portal1/x",
            "http://example.ecwcloud.com/portal1/x",
        ] {
            assert!(c.url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_signed_out_answer_is_recognized() {
        let login = Answer {
            status: 200,
            url: "https://example.ecwcloud.com/portal1/jsp/100mp/login_otp.jsp".into(),
            content_type: Some("text/html".into()),
            body: Vec::new(),
        };
        assert!(Client::signed_out(&login));
        let form = Answer {
            status: 200,
            url: "https://example.ecwcloud.com/portal1/jsp/jspnew/x.jsp".into(),
            content_type: Some("text/html".into()),
            body: br#"<form id="userCred"><input id="loginUser">"#.to_vec(),
        };
        assert!(Client::signed_out(&form));
        let page = Answer {
            body: b"<p>signed in</p>".to_vec(),
            ..form
        };
        assert!(!Client::signed_out(&page));
    }
}
