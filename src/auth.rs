//! `auth login`, `auth status`, `auth logout` and `auth reset`, what
//! `profiles remove` removes, and [`Reader`]: a read on the portal that
//! signs in again by itself when the kept session has ended.
//!
//! A sign-in is the portal account's user name and password, kept with the
//! session's cookies through [`LoginStore`], which alone knows where.

use pk_cli_auth::{AuthLogin, AuthMethod, AuthStatus};
use pk_cli_config::profile::ProfileName;
use pk_cli_core::{output, CliError, Reason};
use pk_cli_secrets::{OnePassword, Secret};
use serde_json::json;

use crate::cli::{LoginCmd, BIN};
use crate::orgs::Org;
use crate::portal::{Answer, Client, Jar};
use crate::session::{self, Login, LoginStore};

/// For the tests and the smoke run only, with [`session::KEYCHAIN_SERVICE_ENV`]
/// set: every practice's portal root is this address instead (a test server
/// on this machine). Ignored otherwise.
pub const TEST_PORTAL_ENV: &str = "ECW_TEST_PORTAL_ROOT";

/// The root a practice is read at: its portal, or under the tests' override
/// a loopback test server.
pub fn root_of(org: &Org) -> Result<String, CliError> {
    if session::hermetic() {
        if let Some(root) = std::env::var(TEST_PORTAL_ENV).ok().filter(|v| !v.trim().is_empty()) {
            let u = url::Url::parse(&root).map_err(|_| CliError::Usage(format!("{TEST_PORTAL_ENV} is not a URL")))?;
            let loopback = match u.host() {
                Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
                Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
                Some(url::Host::Domain(d)) => d == "localhost",
                None => false,
            };
            if !loopback {
                return Err(CliError::Usage(format!(
                    "{TEST_PORTAL_ENV} must be a server on this machine"
                )));
            }
            return Ok(root.trim_end_matches('/').to_string());
        }
    }
    Ok(org.portal.as_str().to_string())
}

/// Whether reads go to a test server (the hermetic override), where a
/// plain file of records may be written.
pub fn test_portal() -> bool {
    session::hermetic()
        && std::env::var(TEST_PORTAL_ENV)
            .ok()
            .is_some_and(|v| !v.trim().is_empty())
}

// ----------------------------------------------------------------- login

pub fn login(
    cmd: &LoginCmd,
    profile: &ProfileName,
    org_name: &str,
    org: &Org,
    json: bool,
    quiet: bool,
) -> Result<(), CliError> {
    let op = OnePassword::new();
    // The secrets first, so a bad flag reaches neither the vault nor the
    // portal.
    let username = match (&cmd.username, &cmd.username_op) {
        (Some(u), None) if !u.trim().is_empty() => Secret::new(u.trim().to_string()),
        (None, Some(reference)) => op.read(reference)?,
        _ => {
            return Err(CliError::Usage(
                "pass --username <NAME> or --username-op <REFERENCE>".into(),
            ))
        }
    };
    if username.is_empty() {
        return Err(CliError::Usage("the user name is empty".into()));
    }
    let password = cmd.password.read_with_op(&cmd.op, &op, Some("Portal password"))?;
    if password.is_empty() {
        return Err(CliError::Usage("the password is empty".into()));
    }
    let store = LoginStore::open()?;
    if !cmd.overwrite {
        let stored = match store.get(profile, org_name) {
            Ok(found) => found.is_some(),
            Err(e) if e.reason() == Some(Reason::CredentialUnreadable) => true,
            Err(e) => return Err(e),
        };
        if stored {
            return Err(CliError::Usage(format!(
                "a sign-in is already stored for profile `{profile}` at `{org_name}`; pass --overwrite to replace it \
                 (`{BIN} auth logout --profile {profile} --org {org_name}` removes it)"
            )));
        }
    }
    let mut client = Client::new(&root_of(org)?, Jar::default())?;
    let home = client.sign_in(&username, &password)?;
    let now = crate::time::now_rfc3339();
    store.put(
        profile,
        org_name,
        &Login {
            username,
            password,
            cookies: Some(Secret::new(client.jar.header())),
            signed_in_at: Some(now.clone()),
            used_at: Some(now),
            home: Some(home),
        },
    )?;
    if !quiet {
        eprintln!("signed in; the sign-in is stored for profile `{profile}` at `{org_name}`");
    }
    if json {
        output::json(&AuthLogin::stored(true).to_json());
    }
    Ok(())
}

// ---------------------------------------------------------------- status

/// `auth status`: local facts only, no request.
pub fn status(profile: &ProfileName, org_name: &str, json: bool, quiet: bool) -> Result<(), CliError> {
    let store = LoginStore::open()?;
    let (stored, login) = match store.get(profile, org_name) {
        Ok(l) => (l.is_some(), l),
        Err(e) if e.reason() == Some(Reason::CredentialUnreadable) => {
            if !quiet {
                eprintln!("warning: {}", e.message());
            }
            (true, None)
        }
        Err(e) => return Err(e),
    };
    let mut status = AuthStatus::new(true, login.is_some(), AuthMethod::Password);
    status.account = Some(format!("{profile}/{org_name}"));
    status.credential_in_keychain = Some(stored);
    let signed_in_at = login.as_ref().and_then(|l| l.signed_in_at.clone());
    let used_at = login.as_ref().and_then(|l| l.used_at.clone());
    let home = login.as_ref().and_then(|l| l.home.clone());
    if json {
        let mut v = status.to_json();
        v["org"] = json!(org_name);
        v["signed_in_at"] = json!(signed_in_at);
        v["used_at"] = json!(used_at);
        v["home"] = json!(home);
        v["renews_itself"] = json!(login.is_some());
        output::json(&v);
    } else {
        status.render();
        if let Some(at) = &signed_in_at {
            println!("Signed in:     {at}");
        }
        if let Some(at) = &used_at {
            println!("Last read:     {at}");
        }
        if let Some(page) = &home {
            println!("Home page:     {page}");
        }
        if login.is_some() {
            println!("Renewal:       signs in again by itself with the stored password");
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- logout

pub fn logout(profile: &ProfileName, org_name: &str, json: bool, quiet: bool) -> Result<(), CliError> {
    let removed = LoginStore::open()?.delete(profile, org_name)?;
    let v = json!({ "schema": "auth-logout/v1", "org": org_name, "session_removed": removed });
    if json {
        output::json(&v);
    } else if !quiet {
        eprintln!(
            "{}",
            if removed {
                format!("removed the sign-in stored for profile `{profile}` at `{org_name}`")
            } else {
                format!("no sign-in was stored for profile `{profile}` at `{org_name}`")
            }
        );
    }
    Ok(())
}

/// Every sign-in stored for a profile, removed (`profiles remove`). Which
/// practices had one.
pub fn forget_profile(profile: &ProfileName) -> Result<Vec<String>, CliError> {
    let store = LoginStore::open()?;
    let orgs = store.orgs_of(profile)?;
    for o in &orgs {
        store.delete(profile, o)?;
    }
    Ok(orgs)
}

// ----------------------------------------------------------------- reset

pub fn reset(force: bool, interactive: bool, json: bool, quiet: bool) -> Result<(), CliError> {
    pk_cli_core::confirm::require_confirmable(force, interactive, "remove every stored sign-in")?;
    pk_cli_core::confirm::confirm(
        force,
        "Remove every stored sign-in and the vault's key from the keychain?",
    )?;
    let removed = LoginStore::open()?.clear()?;
    let v = json!({ "schema": "auth-reset/v1", "removed": removed });
    if json {
        output::json(&v);
    } else if !quiet {
        eprintln!("removed {removed} stored sign-in(s) and the vault's key");
    }
    Ok(())
}

// ---------------------------------------------------------------- reads

/// Reads on one practice's portal as one profile: the kept session, and a
/// new sign-in with the stored user name and password when it has ended.
pub struct Reader {
    store: LoginStore,
    profile: ProfileName,
    org: String,
    login: Login,
    client: Client,
    quiet: bool,
    /// Whether this run has tried a sign-in already: a second ended session
    /// in one run is an error, not another sign-in.
    signed_in: bool,
}

impl Reader {
    pub fn open(profile: &ProfileName, org_name: &str, org: &Org, quiet: bool) -> Result<Reader, CliError> {
        let store = LoginStore::open()?;
        let login = store.load(profile, org_name)?;
        let jar = login
            .cookies
            .as_ref()
            .map(|c| Jar::parse(c.expose()))
            .unwrap_or_default();
        let client = Client::new(&root_of(org)?, jar)?;
        Ok(Reader {
            store,
            profile: profile.clone(),
            org: org_name.to_string(),
            login,
            client,
            quiet,
            signed_in: false,
        })
    }

    /// The page the last sign-in landed on, when it is known.
    pub fn home(&self) -> Option<String> {
        self.login.home.clone()
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    /// GET `path` (under the portal root, or a URL on it). An answer that
    /// says the session ended signs in again once and reads it again.
    pub fn get(&mut self, path: &str) -> Result<Answer, CliError> {
        let url = self.client.url(path)?;
        let first = if self.client.jar.is_empty() {
            None
        } else {
            Some(self.client.get(&url)?)
        };
        let answer = match first {
            Some(a) if !Client::signed_out(&a) => a,
            _ => {
                self.sign_in_again()?;
                let again = self.client.get(&url)?;
                if Client::signed_out(&again) {
                    return Err(CliError::Auth(
                        "the portal answered with its sign-in page right after a sign-in".into(),
                    )
                    .with_remedy("docs/api.md, \"Sessions\"; the read's path may need a page the portal opens first"));
                }
                again
            }
        };
        self.save()?;
        Ok(answer)
    }

    /// Open `page` for its CSRF token, then POST `body` to `path` as the
    /// page's script does. An answer that says the session ended signs in
    /// again once and does both again.
    pub fn post_from(&mut self, page: &str, path: &str, body: &str) -> Result<Answer, CliError> {
        let url = self.client.url(path)?;
        loop {
            let opened = self.get(page)?;
            let csrf = crate::portal::csrf_of(&opened.text()).ok_or_else(|| {
                CliError::Upstream(format!("the portal's page `{page}` carries no CSRF token"))
                    .with_remedy("docs/api.md, \"Reading\", has the pages this ecw expects")
            })?;
            let answer = self.client.post_form(&url, &csrf, body.to_string())?;
            if !Client::signed_out(&answer) {
                self.save()?;
                return Ok(answer);
            }
            self.sign_in_again()?;
        }
    }

    /// Keep the session's cookies and the time of the read.
    fn save(&mut self) -> Result<(), CliError> {
        self.login.used_at = Some(crate::time::now_rfc3339());
        self.login.cookies = Some(Secret::new(self.client.jar.header()));
        self.store.put(&self.profile, &self.org, &self.login)
    }

    /// How many sign-ins this run has tried: 0 or 1.
    pub fn sign_in_attempts(&self) -> u32 {
        u32::from(self.signed_in)
    }

    fn sign_in_again(&mut self) -> Result<(), CliError> {
        if self.signed_in {
            return Err(CliError::Auth("the portal ended the session twice in one run".into()));
        }
        if !self.quiet {
            eprintln!("the kept session has ended; signing in again");
        }
        // Marked before the attempt: a failed sign-in, of any kind, is the
        // run's one. Failed sign-ins count toward the portal's lock.
        self.signed_in = true;
        let home = self
            .client
            .sign_in(&self.login.username, &self.login.password)
            .map_err(|e| {
                if e.is_auth() {
                    e.with_remedy(format!(
                        "{BIN} auth login --profile {} --org {} --overwrite with the account's current password",
                        self.profile, self.org
                    ))
                } else {
                    e
                }
            })?;
        self.login.home = Some(home);
        self.login.signed_in_at = Some(crate::time::now_rfc3339());
        Ok(())
    }
}

/// `api GET <PATH>`: the answer's body on stdout or to a file, its status
/// and type on stderr.
pub fn api(
    reader: &mut Reader,
    method: &str,
    path: &str,
    output: Option<&std::path::Path>,
    quiet: bool,
) -> Result<(), CliError> {
    if !method.eq_ignore_ascii_case("GET") {
        return Err(CliError::Usage(format!(
            "`{method}`: ecw is read-only and sends GET alone"
        )));
    }
    let a = reader.get(path)?;
    if !quiet {
        eprintln!(
            "{} {} ({} bytes)",
            a.status,
            a.content_type.as_deref().unwrap_or("no type"),
            a.body.len()
        );
    }
    match output {
        Some(p) => crate::fsutil::write_private(p, &a.body)?,
        None => {
            use std::io::Write;
            std::io::stdout()
                .write_all(&a.body)
                .map_err(|e| CliError::Other(format!("writing stdout: {e}")))?;
        }
    }
    if a.status >= 400 {
        return Err(CliError::Upstream(format!("the portal answered {}", a.status)));
    }
    Ok(())
}
