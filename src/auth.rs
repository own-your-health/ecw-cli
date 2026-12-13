//! `auth login`, `auth status`, `auth logout` and `auth reset`, what
//! `profiles remove` removes, and [`Reader`]: a read on the portal that
//! signs in again by itself when the kept session has ended.
//!
//! A sign-in is the portal account's user name and password, kept with the
//! session's cookies through [`LoginStore`], which alone knows where.

use std::cell::Cell;
use std::io::Write;
use std::time::Duration;

use pk_cli_auth::profile::store_signin;
use pk_cli_auth::vault::{Held, KEY_UNUSABLE};
use pk_cli_auth::{AuthLogin, AuthMethod, AuthStatus};
use pk_cli_config::profile::command::DropEntry;
use pk_cli_config::profile::leftovers::{Leftover, Leftovers, LeftoversArgs};
use pk_cli_config::profile::{ProfileName, Profiles, StoredProfile};
use pk_cli_config::ConfigStore;
use pk_cli_core::{confirm, output, CliError};
use pk_cli_secrets::{OnePassword, Secret};
use serde_json::json;

use crate::app::configured;
use crate::cli::{LoginCmd, BIN};
use crate::orgs::Org;
use crate::password_guard::{send_password, PasswordBlock, PasswordGuard, Sender, Why};
use crate::portal::{Answer, Client, Jar};
use crate::reauth::RunRenewal;
use crate::session::{self, Login, LoginStore, Seen};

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

/// `auth login`. `load` reads the profiles as they are now: a sign-in whose
/// profile was removed meanwhile stores nothing.
pub fn login(
    cmd: &LoginCmd,
    signed_in: &StoredProfile,
    org_name: &str,
    org: &Org,
    json: bool,
    quiet: bool,
    load: impl Fn() -> Result<Profiles, CliError>,
) -> Result<(), CliError> {
    login_in(&LoginStore::open()?, cmd, signed_in, org_name, org, json, quiet, load)
}

/// [`login`], into `store`.
#[allow(clippy::too_many_arguments)]
fn login_in(
    store: &LoginStore,
    cmd: &LoginCmd,
    signed_in: &StoredProfile,
    org_name: &str,
    org: &Org,
    json: bool,
    quiet: bool,
    load: impl Fn() -> Result<Profiles, CliError>,
) -> Result<(), CliError> {
    let profile = signed_in.name();
    if cmd.username_op.is_none() && cmd.username.as_deref().is_none_or(|u| u.trim().is_empty()) {
        return Err(CliError::Usage(
            "pass --username <USERNAME> or --username-op <REFERENCE>".into(),
        ));
    }
    // The keychain before a secret is read: what could not be stored is not
    // asked for, and no sign-in is spent on it.
    store.before_signin()?;
    let stored = !matches!(store.held(signed_in, org_name)?, Held::Nothing);
    if stored && !cmd.overwrite {
        return Err(CliError::Usage(format!(
            "a sign-in is already stored for profile `{profile}` at `{org_name}`; pass --overwrite to replace it \
             (`{BIN} auth logout --profile {profile} --org {org_name}` removes it)"
        )));
    }
    let op = OnePassword::new();
    let username = match (&cmd.username, &cmd.username_op) {
        (Some(u), None) if !u.trim().is_empty() => Secret::new(u.trim().to_string()),
        (None, Some(reference)) => op.read(reference)?,
        _ => unreachable!("checked above"),
    };
    if username.is_empty() {
        return Err(CliError::Usage("the user name is empty".into()));
    }
    let password = cmd.password.read_with_op(&cmd.op, &op, Some("Portal password"))?;
    if password.is_empty() {
        return Err(CliError::Usage("the password is empty".into()));
    }
    let mut client = Client::new(&root_of(org)?, Jar::default())?;
    let home = client
        .sign_in(&username, &password)
        .map_err(|unsigned| unsigned.error)?;
    let now = crate::time::now_rfc3339();
    let login = Login {
        username,
        password,
        cookies: Some(Secret::new(client.jar.header())),
        signed_in_at: Some(now.clone()),
        used_at: Some(now),
        home: Some(home),
        guard: PasswordGuard::for_new_password()?,
    };
    store_signin(&store.lock, load, signed_in, |_| store.put(signed_in, org_name, &login))?;
    if !quiet {
        eprintln!("signed in; the sign-in is stored for profile `{profile}` at `{org_name}`");
    }
    if json {
        output::json(&AuthLogin::stored(true).to_json());
    }
    Ok(())
}

/// The command that stores a password again.
fn sign_in_again(profile: &ProfileName, org: &str) -> String {
    format!("{BIN} auth login --overwrite --profile {profile} --org {org} --username <USERNAME> --stdin")
}

/// What a person can do about `block`.
fn way_on(profile: &ProfileName, org: &str, block: &PasswordBlock) -> String {
    let new = sign_in_again(profile, org);
    let retry = format!("{BIN} auth retry --profile {profile} --org {org}");
    match (block.why, &block.again_at) {
        (_, Some(at)) => format!("a command after {at} sends it once more, and {retry} now"),
        (Why::Refused, None) => format!("with the account's current password, {new}"),
        (Why::Locked, None) => format!(
            "wait, or reset the password on the portal's own sign-in page or with the practice; then {new}, or with the \
             same password {retry}"
        ),
        // A code at every sign-in: each try would send another one.
        (Why::NeedsPerson, None) => format!(
            "sign in on the portal's own page and finish what it asks. Once it asks for nothing more, {retry}, or \
             with another password, {new}. If it asks for a code each time, turn that off there first, or read the \
             account on that page"
        ),
        (Why::OutcomeUnknown, None) => format!("{retry} sends it once more; with another password, {new}"),
    }
}

/// An earlier run's try of the stored password stops this one. Nothing is sent.
fn blocked(profile: &ProfileName, org: &str, block: &PasswordBlock) -> CliError {
    CliError::Auth(format!(
        "the password stored for profile `{profile}` at `{org}` was sent on {}, and the portal {}; it is not sent \
         again {}, since failed sign-ins can lock the account",
        block.at,
        block.why.said(),
        match &block.again_at {
            Some(at) => format!("before {at}"),
            None => "by itself".into(),
        }
    ))
    .because(block.why.reason())
    .with_remedy(way_on(profile, org, block))
}

// ---------------------------------------------------------------- status

/// Whether the profile has an entry at the practice, and the sign-in in it. A key that was not
/// given or is lost is an error: neither says the profile is signed out. A
/// damaged entry is there, with no sign-in to read and a warning on `say`.
fn held_by(
    store: &LoginStore,
    profile: &StoredProfile,
    org_name: &str,
    say: &mut dyn Write,
) -> Result<(bool, Option<Login>), CliError> {
    Ok(match store.held(profile, org_name)? {
        Held::Nothing => (false, None),
        Held::Is(login) => (true, Some(login)),
        Held::Lost(e) if e.reason() == Some(KEY_UNUSABLE) => return Err(e),
        Held::Lost(e) => {
            let name = profile.name();
            let _ = writeln!(
                say,
                "warning: the sign-in stored for profile `{name}` at `{org_name}`: {e}"
            );
            (true, None)
        }
    })
}

/// `password_block` in `auth-status/v1`, as cli-common v0.57.0 prints it.
fn block_json(b: &PasswordBlock) -> serde_json::Value {
    let mut v = json!({ "reason": b.why.reason().slug(), "at": b.at });
    if let Some(at) = &b.again_at {
        v["again_at"] = json!(at);
    }
    v
}

/// `auth status`: local facts only, no request.
pub fn status(stored_profile: &StoredProfile, org_name: &str, json: bool, quiet: bool) -> Result<(), CliError> {
    let profile = stored_profile.name();
    let mut say: Box<dyn Write> = match quiet {
        true => Box::new(std::io::sink()),
        false => Box::new(std::io::stderr()),
    };
    let (stored, login) = held_by(&LoginStore::open()?, stored_profile, org_name, &mut *say)?;
    let record = login.as_ref().and_then(|l| l.guard.record().cloned());
    let stopped = login
        .as_ref()
        .is_some_and(|l| l.guard.blocked(crate::time::now()).is_some());
    let mut status = AuthStatus::new(true, login.is_some() && !stopped, AuthMethod::Password);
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
        v["renews_itself"] = json!(login.is_some() && !stopped);
        if let Some(b) = &record {
            v["password_block"] = block_json(b);
        }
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
        if let Some(b) = &record {
            println!("Password:      sent on {}; the portal {}", b.at, b.why.said());
            println!("               {}", way_on(profile, org_name, b));
        } else if login.is_some() {
            println!("Renewal:       signs in again by itself with the stored password");
        }
    }
    Ok(())
}

// ----------------------------------------------------------------- retry

/// `auth retry`: a person confirmed that the stored password is sent once more,
/// after a try that stopped the runs. Whatever comes of it is on record again.
pub fn retry(
    config: ConfigStore,
    profile: &StoredProfile,
    org_name: &str,
    org: &Org,
    common: &pk_cli_core::CommonArgs,
    force: bool,
) -> Result<(), CliError> {
    let what = "send the stored password once more";
    confirm::require_confirmable(force, common.interactive(), what)?;
    let mut reader = Reader::open(config, profile, org_name, org, common.quiet)?;
    let Some(block) = reader.login.guard.record().cloned() else {
        // `signed_in` says that a sign-in is stored, as `auth status` does. Nobody
        // asked whether its password is right: `sent`.
        if common.json {
            output::json(&json!({ "schema": "auth-retry/v1", "signed_in": true, "sent": false, "org": org_name }));
        } else if !common.quiet {
            eprintln!(
                "nothing to retry: no failed try holds back the password stored for profile `{}` at `{org_name}`",
                profile.name()
            );
        }
        return Ok(());
    };
    let question = format!(
        "The password was sent on {} and the portal {}. Send it once more? A failed sign-in counts toward the \
         account's lock",
        block.at,
        block.why.said()
    );
    confirm::confirm(force, &question)?;
    reader.sign_in_again(Sender::Person(&block))?;
    if common.json {
        output::json(&json!({ "schema": "auth-retry/v1", "signed_in": true, "sent": true, "org": org_name }));
    } else if !common.quiet {
        eprintln!("signed in; commands sign in by themselves again");
    }
    Ok(())
}

// ---------------------------------------------------------------- logout

pub fn logout(profile: &StoredProfile, org_name: &str, json: bool, quiet: bool) -> Result<(), CliError> {
    let store = LoginStore::open()?;
    let removed = !store.lock.forget(|| store.delete(profile, &[org_name]))?.is_empty();
    let profile = profile.name();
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

/// `profiles remove`: the profile's sign-in at each practice of the config;
/// `drop_entry` takes the profile out of the config under the lock. A vault key
/// is not needed. What was stored through another `--config`, at a practice
/// this one does not have, is in `profiles leftovers` after.
pub fn remove_login(
    store: &LoginStore,
    gone: &StoredProfile,
    orgs: &[&str],
    drop_entry: DropEntry<'_>,
) -> Result<(), CliError> {
    store.reachable()?;
    store
        .lock
        .forget_then(|| store.delete(gone, orgs), drop_entry)
        .map(drop)
}

/// What `profiles remove` says it did not remove: it clears the practices of
/// this config. `None` when nothing is left.
pub fn left_note(store: &LoginStore, gone: &StoredProfile) -> Option<String> {
    let name = gone.name();
    match store.kept_elsewhere(gone) {
        Some(at) if at.is_empty() => None,
        Some(at) => Some(format!(
            "`{name}` still has a sign-in stored at {}, which this config has no practice for: `{BIN} profiles \
             leftovers --remove {}` removes it",
            at.join(", "),
            gone.storage()
        )),
        None => Some(format!(
            "only `{name}`'s sign-ins at the practices in this config were removed: `{BIN} profiles leftovers` lists \
             any stored through another --config"
        )),
    }
}

/// `profiles leftovers --remove`: refused, with nothing changed, when the
/// vault's key was not given or is lost.
pub fn remove_leftover(store: &LoginStore, left: &Leftover) -> Result<(), CliError> {
    store.read_key()?;
    store.remove_leftover(left)
}

// ----------------------------------------------------------------- reset

/// What `auth reset` asks. One vault serves every `--config`, so it names
/// how many sign-ins no profile of this one has, when the vault can be
/// listed without a keychain dialog; its key is often why one resets it.
fn reset_question(store: &LoginStore, load: impl FnOnce() -> Result<Profiles, CliError>) -> String {
    let quietly = LeftoversArgs {
        no_dialog: true,
        ..Default::default()
    };
    let others = load().and_then(|profiles| {
        let mut found = Leftovers::new(BIN, &profiles)?;
        store.leftovers(&quietly, &mut found)?;
        Ok(found.list().leftovers.iter().map(|l| l.entries).sum::<usize>())
    });
    let others = match others {
        Ok(0) | Err(_) => String::new(),
        Ok(1) => ", 1 of them of no profile in this config".into(),
        Ok(n) => format!(", {n} of them of no profile in this config"),
    };
    format!(
        "Remove every sign-in in {BIN}'s vault{others}, and the vault's key? The portal is not told. \
         Every --config shares the vault. Each profile signs in again after"
    )
}

/// `auth reset`: every sign-in in the vault and its key, whichever `--config`
/// they are of, removed under the refresh lock and the vault's key lock
/// ([`LoginStore::clear`]). For a key that is lost or damaged, when no
/// sign-in reads; the profiles stay.
/// Destructive, so it asks on a terminal and needs `--force` otherwise
/// (exit 6), decided before the vault is opened.
pub fn reset(
    force: bool,
    interactive: bool,
    json: bool,
    quiet: bool,
    load: impl FnOnce() -> Result<Profiles, CliError>,
) -> Result<(), CliError> {
    let what = "remove every --config's sign-ins and the vault's key";
    pk_cli_core::confirm::require_confirmable(force, interactive, what)?;
    let store = LoginStore::open()?;
    if !force {
        pk_cli_core::confirm::confirm(force, &reset_question(&store, load))?;
    }
    let removed = store.clear()?;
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
    config: ConfigStore,
    profile: StoredProfile,
    org: String,
    login: Login,
    /// The stored sign-in `login` came from.
    seen: Seen,
    write_backs: WriteBacks,
    client: Client,
    quiet: bool,
    /// The cookies as this run last read or wrote them in the vault.
    kept: Option<String>,
    /// Whether this run has tried a sign-in already: a second ended session
    /// in one run is an error, not another sign-in.
    signed_in: bool,
    /// Raised for each new session this run reads with: its own sign-in, or one
    /// another run stored.
    session: u32,
    renewal: RunRenewal,
}

/// A run's writes of its sign-in back to the vault. The read each follows went
/// as it went, so a failure is a warning, once per run.
#[derive(Default)]
struct WriteBacks {
    /// `--quiet`: the warning is left out.
    quiet: bool,
    warned: bool,
    /// Another process kept the lock for the whole wait. Waiting again after
    /// every request could hold the run up for minutes, so it writes no more.
    lock_held: bool,
}

impl WriteBacks {
    /// Whether it wrote.
    fn run(&mut self, write: impl FnOnce() -> Result<bool, CliError>) -> bool {
        if self.lock_held {
            return false;
        }
        write().unwrap_or_else(|e| {
            // The kind of a lock that was held, and of a keychain out of reach,
            // which a later write in this run does not get past either.
            self.lock_held = matches!(e.base(), CliError::Upstream(_));
            if !self.warned && !self.quiet {
                eprintln!("warning: the sign-in's changes were not stored: {}", e.message());
                self.warned = true;
            }
            false
        })
    }
}

impl Reader {
    /// `config` says, when a change of the sign-in is kept, whether the profile
    /// is still there.
    pub fn open(
        config: ConfigStore,
        profile: &StoredProfile,
        org_name: &str,
        org: &Org,
        quiet: bool,
    ) -> Result<Reader, CliError> {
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
            config,
            profile: profile.clone(),
            seen: login.seen(),
            write_backs: WriteBacks {
                quiet,
                ..Default::default()
            },
            org: org_name.to_string(),
            kept: cookies_of(&login),
            login,
            client,
            quiet,
            signed_in: false,
            session: 0,
            renewal: RunRenewal::default(),
        })
    }

    /// The page the last sign-in landed on, when it is known.
    pub fn home(&self) -> Option<String> {
        self.login.home.clone()
    }

    /// Whether `e` ends an export rather than skips one thing: the sign-in is
    /// refused, or it could not be renewed, and then nothing more can be read.
    pub fn over(&self, e: &CliError) -> bool {
        e.is_auth() || self.renewal.failed()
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
                self.sign_in_again(Sender::Run)?;
                let mut again = self.client.get(&url)?;
                // What it found can be another run's session, ended since.
                if Client::signed_out(&again) && !self.signed_in {
                    self.sign_in_again(Sender::Run)?;
                    again = self.client.get(&url)?;
                }
                if Client::signed_out(&again) {
                    return Err(CliError::Auth(
                        "the portal answered with its sign-in page right after a sign-in".into(),
                    )
                    .with_remedy("docs/api.md, \"Sessions\"; the read's path may need a page the portal opens first"));
                }
                again
            }
        };
        self.save();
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
                self.save();
                return Ok(answer);
            }
            self.sign_in_again(Sender::Run)?;
        }
    }

    /// Keep the time of the read, and the cookies while the stored ones are those
    /// this run has: another run can have signed in since. Not over another
    /// sign-in, and not for a profile that was removed meanwhile.
    fn save(&mut self) {
        let (kept, now) = (self.kept.clone(), self.client.jar.header());
        let stored_now = Cell::new(false);
        let load = || configured(&self.config);
        let wrote = self.write_backs.run(|| {
            self.store
                .put_back(load, &self.profile, &self.org, &self.seen, |stored| {
                    stored.used_at = Some(crate::time::now_rfc3339());
                    if cookies_of(stored) == kept {
                        stored.cookies = Some(Secret::new(now.clone()));
                        stored_now.set(true);
                    }
                })
        });
        // A failed write left the cookies there: the next one tries again.
        if wrote && stored_now.get() {
            self.kept = Some(now);
        }
    }

    /// Which session this run reads with. What the portal keeps on one (the
    /// health record's steps) is not on the next.
    pub fn session(&self) -> u32 {
        self.session
    }

    /// [`sign_in_again_now`](Self::sign_in_again_now), whose failure is the run's
    /// one ([`RunRenewal`]).
    fn sign_in_again(&mut self, sender: Sender<'_>) -> Result<(), CliError> {
        let renewal = std::mem::take(&mut self.renewal);
        let done = renewal.renew(|| self.sign_in_again_now(sender));
        self.renewal = renewal;
        done
    }

    /// A session again, under the lock ([`LoginStore::renew`]): the one another
    /// run stored meanwhile, or a new sign-in with the password as it is stored
    /// now, unless an earlier try of it stops this one.
    fn sign_in_again_now(&mut self, sender: Sender<'_>) -> Result<(), CliError> {
        if self.signed_in {
            return Err(CliError::Auth("the portal ended the session twice in one run".into()));
        }
        let (client, quiet, kept) = (&mut self.client, self.quiet, &self.kept);
        let (profile, org) = (self.profile.name(), self.org.as_str());
        let (asked, sent) = (Cell::new(false), Cell::new(false));
        let config = &self.config;
        let renewed = self.store.renew(
            || configured(config),
            &self.profile,
            org,
            &self.login.username,
            |stored| match sender {
                Sender::Run => cookies_of(stored) == *kept || stored.cookies.is_none(),
                // `send_password` compares what is there with what was confirmed.
                Sender::Person(_) => true,
            },
            |stored, save| {
                // Marked before the attempt: a failed sign-in, of any kind, is the
                // run's one. Failed sign-ins count toward the portal's lock.
                asked.set(true);
                let home = send_password(
                    stored,
                    |l| &mut l.guard,
                    crate::time::now(),
                    sender,
                    save,
                    |b| blocked(profile, org, b),
                    |l| {
                        sent.set(true);
                        if !quiet {
                            eprintln!("the kept session has ended; signing in again");
                        }
                        client.limit(Some(RENEWAL_LIMIT));
                        let home = client.sign_in(&l.username, &l.password);
                        client.limit(None);
                        home
                    },
                )
                .map_err(|e| match stored.guard.record() {
                    // Nothing was sent: the error says itself what to do.
                    _ if !sent.get() => e,
                    // The first run it happened to says what to do too.
                    Some(b) if e.reason() != Some(b.why.reason()) || b.why != Why::Locked => {
                        e.with_remedy(way_on(profile, org, b))
                    }
                    None if e.is_auth() && e.remedy().is_none() => e.with_remedy(sign_in_again(profile, org)),
                    _ => e,
                })?;
                stored.home = Some(home);
                stored.cookies = Some(Secret::new(client.jar.header()));
                stored.signed_in_at = Some(crate::time::now_rfc3339());
                Ok(())
            },
        );
        self.signed_in |= asked.get();
        let (login, unstored) = renewed?;
        self.session += 1;
        self.kept = cookies_of(&login);
        self.client.jar = self.kept.as_deref().map(Jar::parse).unwrap_or_default();
        self.seen = login.seen();
        self.login = login;
        match (sender, unstored) {
            (Sender::Run, Some(e)) => drop(self.write_backs.run(|| Err(e))),
            // The record is still there, and stops the next command.
            (Sender::Person(_), Some(e)) => {
                return Err(e.with_note("the password signed in, but that could not be stored, so commands still stop"))
            }
            (_, None) => {}
        }
        Ok(())
    }
}

/// How long a sign-in's requests may take together. It holds the lock, which
/// another run waits 75 seconds for.
const RENEWAL_LIMIT: Duration = Duration::from_secs(60);

fn cookies_of(login: &Login) -> Option<String> {
    login.cookies.as_ref().map(|c| c.expose().to_string())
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

#[cfg(test)]
mod tests {
    use super::*;
    use pk_cli_auth::refresh_lock::RefreshLock;
    use pk_cli_auth::vault::{MemoryKeys, Refusal, Vault};
    use pk_cli_config::profile::{ProfileName, StorageName};
    use std::cell::Cell;
    use std::sync::Arc;
    use std::time::Duration;

    /// A vault folder of the test's own, not made yet.
    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("ecw-auth-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// A profile a release from before storage names added.
    fn stored(name: &str) -> StoredProfile {
        let profiles: Profiles = serde_json::from_str(&format!(r#"{{"{name}":{{}}}}"#)).unwrap();
        profiles.stored(&ProfileName::parse(name).unwrap()).unwrap()
    }

    fn dummy() -> Login {
        Login {
            username: Secret::new("dummy-user"),
            password: Secret::new("dummy-password"),
            cookies: None,
            signed_in_at: Some("2026-01-02T03:04:05Z".into()),
            used_at: None,
            guard: Default::default(),
            home: None,
        }
    }

    /// One vault serves every `--config`: the question says so, with how many
    /// sign-ins are of no profile here. Counting them asks the person nothing:
    /// with a keychain that would show a dialog, the number is left out.
    #[test]
    fn a_reset_says_what_it_takes_from_other_configs() {
        let dir = temp_dir("reset");
        let keys = Arc::new(MemoryKeys::new());
        let open = || LoginStore::with_vault(Vault::new(keys.clone(), dir.join("vault")));
        for name in ["adult1", "adult2"] {
            open().put(&stored(name), "clinic", &dummy()).unwrap();
        }
        let one = || Ok(serde_json::from_str(r#"{"adult1":{}}"#).unwrap());
        let asked = reset_question(&open(), one);
        assert!(asked.contains("vault, 1 of them of no profile"), "{asked}");
        keys.refuse(Refusal::Denied);
        let reads = keys.reads();
        let asked = reset_question(&open(), one);
        assert!(!asked.contains("of them"), "{asked}");
        assert!(asked.contains("Every --config shares the vault"), "{asked}");
        assert_eq!(keys.reads(), reads, "a dialog");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `auth status` of an entry that does not read: it is there, and not signed
    /// in. Another profile's is not touched by it.
    #[test]
    fn a_damaged_entry_is_stored_and_not_signed_in() {
        let dir = temp_dir("damaged");
        let keys = Arc::new(MemoryKeys::new());
        let open = || LoginStore::with_vault(Vault::new(keys.clone(), dir.join("vault")));
        for name in ["adult1", "adult2"] {
            open().put(&stored(name), "clinic", &dummy()).unwrap();
        }
        let vault = Vault::new(keys.clone(), dir.join("vault"));
        vault.put("adult1/clinic", &Secret::new("not-a-sign-in")).unwrap();
        let of = |name: &str| {
            let mut said = Vec::new();
            let held = held_by(&open(), &stored(name), "clinic", &mut said).unwrap();
            (held, String::from_utf8(said).unwrap())
        };
        let (held, said) = of("adult1");
        assert!(matches!(held, (true, None)));
        assert!(
            said.starts_with("warning: the sign-in stored for profile `adult1` at `clinic`: "),
            "{said}"
        );
        assert!(said.contains("ecw auth logout --profile adult1 --org clinic"), "{said}");
        assert!(!said.contains("not-a-sign-in"), "{said}");
        let (held, said) = of("adult2");
        assert!(matches!(held, (true, Some(_))) && said.is_empty());
        assert!(matches!(of("adult3").0, (false, None)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A stored sign-in, also one that does not read, is replaced only with
    /// `--overwrite`, which is said before the password is read.
    #[test]
    fn a_stored_sign_in_is_replaced_with_overwrite_only() {
        use clap::Parser;
        let dir = temp_dir("overwrite");
        let keys = Arc::new(MemoryKeys::new());
        let open = || LoginStore::with_vault(Vault::new(keys.clone(), dir.join("vault")));
        let there: Profiles = serde_json::from_str(r#"{"adult1":{}}"#).unwrap();
        let org = crate::orgs::Org {
            portal: crate::orgs::Portal::parse("https://example.ecwcloud.com/portal1/").unwrap(),
        };
        // A variable that is not set is exit 2 as well, with another message.
        let refused = |words: &[&str]| {
            let base = [
                "ecw",
                "auth",
                "login",
                "--org",
                "clinic",
                "--username",
                "u",
                "--from-env",
                "ECW_TEST_NOT_SET",
            ];
            let cli = crate::cli::Cli::try_parse_from(base.iter().chain(words)).unwrap();
            let crate::cli::Command::Auth(crate::cli::AuthCmd::Login(cmd)) = cli.command else {
                panic!("not auth login")
            };
            let load = || Ok(there.clone());
            login_in(&open(), &cmd, &stored("adult1"), "clinic", &org, false, true, load).unwrap_err()
        };
        let vault = Vault::new(keys.clone(), dir.join("vault"));
        for damaged in [false, true] {
            open().put(&stored("adult1"), "clinic", &dummy()).unwrap();
            if damaged {
                vault.put("adult1/clinic", &Secret::new("not-a-sign-in")).unwrap();
            }
            let e = refused(&[]);
            assert_eq!(e.exit_code(), 2, "{e}");
            assert!(e.message().contains("already stored"), "{e}");
            assert!(refused(&["--overwrite"]).message().contains("ECW_TEST_NOT_SET"));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A keychain that does not give the key has lost nothing: a new sign-in
    /// and the removal of a leftover stop before a secret is read, with every
    /// file as it was, also for a profile with none beside another's, and `auth
    /// status` has the error. `auth logout` and `profiles remove` read no key,
    /// and stop only where nothing can be deleted. With the key lost, each names
    /// the way out.
    #[test]
    fn a_keychain_that_does_not_give_the_key_stops_with_nothing_changed() {
        let dir = temp_dir("refused");
        let keys = Arc::new(MemoryKeys::new());
        let open = || LoginStore::with_vault(Vault::new(keys.clone(), dir.join("vault")));
        let profiles: Profiles = serde_json::from_str(r#"{"adult1":{},"adult3":{}}"#).unwrap();
        let org = crate::orgs::Org {
            portal: crate::orgs::Portal::parse("https://example.ecwcloud.com/portal1/").unwrap(),
        };
        // Reaching the password would be exit 2: the variable is not set.
        let cmd = {
            use clap::Parser;
            let words = [
                "ecw",
                "auth",
                "login",
                "--org",
                "clinic",
                "--username",
                "u",
                "--from-env",
                "ECW_TEST_NOT_SET",
                "--overwrite",
            ];
            match crate::cli::Cli::try_parse_from(words).unwrap().command {
                crate::cli::Command::Auth(crate::cli::AuthCmd::Login(cmd)) => cmd,
                _ => panic!("not auth login"),
            }
        };
        let sign_in = |who: &str| {
            login_in(&open(), &cmd, &stored(who), "clinic", &org, false, true, || {
                Ok(profiles.clone())
            })
        };
        let status = || held_by(&open(), &stored("adult1"), "clinic", &mut Vec::new()).map(drop);
        let left = Leftover {
            storage_name: StorageName::parse("adult2").unwrap(),
            entries: 1,
            browser_profile: false,
            files: 0,
        };
        let leftover = || remove_leftover(&open(), &left);
        for name in ["adult1", "adult2"] {
            open().put(&stored(name), "clinic", &dummy()).unwrap();
        }
        let files = || {
            let all = std::fs::read_dir(dir.join("vault")).unwrap();
            let mut all: Vec<_> = all.map(|f| f.unwrap().path()).collect();
            all.sort();
            let read = |f: std::path::PathBuf| (f.clone(), std::fs::read(f).unwrap());
            all.into_iter().map(read).collect::<Vec<_>>()
        };
        let before = files();
        let dropped = Cell::new(0);
        let remove = || {
            let drop_entry = || {
                dropped.set(dropped.get() + 1);
                Ok(())
            };
            remove_login(&open(), &stored("adult1"), &["clinic"], &drop_entry)
        };
        let refusals = Refusal::ALL.map(Some).into_iter().chain([None]);
        for (how, code) in refusals.zip([1, 3, 3, 5]) {
            match how {
                Some(how) => keys.refuse(how),
                None => keys.cut_off(),
            }
            for r in [sign_in("adult1"), sign_in("adult3"), status(), leftover()] {
                let e = r.unwrap_err();
                assert!(e.key_not_given(), "{how:?}: {e}");
                assert_eq!((e.exit_code(), files()), (code, before.clone()), "{how:?}: {e}");
            }
            if how.is_none() {
                assert_eq!(remove().unwrap_err().exit_code(), 5);
                assert_eq!((files(), dropped.get()), (before.clone(), 0));
            }
            keys.reconnect();
        }
        assert_eq!(sign_in("adult1").unwrap_err().exit_code(), 2);
        keys.forget();
        for r in [sign_in("adult1"), sign_in("adult3"), status(), leftover()] {
            let e = r.unwrap_err();
            assert!(e.remedy().unwrap().starts_with("ecw auth reset"), "{e}");
            assert_eq!(files(), before);
        }
        let reads = keys.reads();
        remove().unwrap();
        assert_eq!((files().len(), dropped.get()), (before.len() - 1, 1));
        assert_eq!(keys.reads(), reads, "a dialog");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A sign-in at a practice this config does not have stays after a removal,
    /// which says so without a dialog: by name when the key is at hand, and that
    /// it did not look when it is not.
    #[test]
    fn a_removal_says_what_it_left_at_another_configs_practice() {
        let dir = temp_dir("elsewhere");
        let keys = Arc::new(MemoryKeys::new());
        let open = || LoginStore::with_vault(Vault::new(keys.clone(), dir.join("vault")));
        let (adult1, adult2) = (stored("adult1"), stored("adult2"));
        for (who, org) in [(&adult1, "clinic"), (&adult1, "other"), (&adult2, "clinic")] {
            open().put(who, org, &dummy()).unwrap();
        }
        remove_login(&open(), &adult1, &["clinic"], &|| Ok(())).unwrap();
        let said = left_note(&open(), &adult1).unwrap();
        assert!(said.contains("at other, "), "{said}");
        assert!(said.contains("profiles leftovers --remove adult1`"), "{said}");
        let reads = keys.reads();
        keys.refuse(Refusal::Denied);
        let said = left_note(&open(), &adult1).unwrap();
        assert!(said.contains("lists any stored through"), "{said}");
        assert_eq!(keys.reads(), reads, "a dialog");
        keys.reconnect();
        remove_login(&open(), &adult2, &["clinic"], &|| Ok(())).unwrap();
        assert_eq!(left_note(&open(), &adult2), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A lock another process keeps is waited for once in a run. Any other
    /// failure is over at once, so the next change is tried again.
    #[test]
    fn a_lock_that_is_held_is_waited_for_once_in_a_run() {
        let lock = RefreshLock::for_test().wait_at_most(Duration::from_millis(50));
        let tried = Cell::new(0);
        let mut runs = WriteBacks::default();
        let mut write = |answer: fn() -> Result<bool, CliError>| {
            let wrote = runs.run(|| {
                tried.set(tried.get() + 1);
                lock.hold(answer)
            });
            (tried.get(), wrote, runs.warned)
        };
        assert_eq!(write(|| Ok(true)), (1, true, false));
        let unread = || Err(CliError::Other("the config does not read".into()));
        assert_eq!(write(unread), (2, false, true));
        let held = RefreshLock::at(lock.path()).hold(|| Ok([write(|| Ok(true)), write(|| Ok(true))]));
        assert_eq!(held.unwrap(), [(3, false, true); 2]);
        assert_eq!(write(|| Ok(true)), (3, false, true));
    }
}
