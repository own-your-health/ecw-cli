//! Where a profile's sign-in at a practice is kept: the one seam that knows.
//!
//! A [`Login`] is the portal account's user name and password, and the
//! portal session the last sign-in got (its cookies). It is kept as one JSON
//! entry per profile and practice, `<profile>/<org>`, in ecw's vault
//! (`pk_cli_auth::vault`, cli-common DESIGN.md §2.5): each entry an
//! encrypted owner-only file under `~/.config/ecw/vault/`, all under one
//! key, the keychain item `vault-key` in `piekstra.ecw`. A new build of ecw
//! asks the keychain once however many sign-ins are stored, and a run with
//! nothing stored reads no keychain item at all.
//!
//! [`KEYCHAIN_SERVICE_ENV`] is for the tests and the smoke run: while it is
//! set, the vault is under `$XDG_CONFIG_HOME/ecw/vault`, which must then be
//! set, and its key is a file beside it ([`TestFileKeys`]), not a keychain
//! item. A test's vault is never the owner's, and no test reads or writes
//! the keychain, so none can raise its dialog.

use std::path::PathBuf;

use pk_cli_auth::vault::KeyStore;
use pk_cli_auth::vault::{self, Vault};
use pk_cli_config::profile::ProfileName;
use pk_cli_core::{CliError, Reason};
use pk_cli_secrets::Secret;
use serde::{Deserialize, Serialize};

use crate::cli::BIN;

/// Names the keychain service holding the vault's key instead of
/// `piekstra.ecw`, and moves the vault under `$XDG_CONFIG_HOME`. For the
/// tests and the smoke run only.
pub const KEYCHAIN_SERVICE_ENV: &str = "ECW_KEYCHAIN_SERVICE";

/// A stored sign-in. The password and the cookies are secrets; the user
/// name is kept beside them and never printed.
pub struct Login {
    pub username: Secret,
    pub password: Secret,
    /// The `Cookie` header of the last session, if one is kept.
    pub cookies: Option<Secret>,
    /// When the account last signed in, RFC 3339 UTC.
    pub signed_in_at: Option<String>,
    /// When a read last went through on the session, RFC 3339 UTC.
    pub used_at: Option<String>,
    /// The page the last sign-in landed on: a path under the portal's root,
    /// without its query.
    pub home: Option<String>,
}

#[derive(Serialize)]
struct EntryOut<'a> {
    username: &'a str,
    password: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    cookies: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    signed_in_at: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    used_at: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    home: Option<&'a str>,
}

#[derive(Deserialize)]
struct EntryIn {
    username: String,
    password: String,
    #[serde(default)]
    cookies: Option<String>,
    #[serde(default)]
    signed_in_at: Option<String>,
    #[serde(default)]
    used_at: Option<String>,
    #[serde(default)]
    home: Option<String>,
}

impl Login {
    fn entry(&self) -> EntryOut<'_> {
        EntryOut {
            username: self.username.expose(),
            password: self.password.expose(),
            cookies: self.cookies.as_ref().map(Secret::expose),
            signed_in_at: self.signed_in_at.as_deref(),
            used_at: self.used_at.as_deref(),
            home: self.home.as_deref(),
        }
    }

    /// The sign-in an entry holds; `None` for one with an empty user name or
    /// password.
    fn from_entry(read: EntryIn) -> Option<Login> {
        (!read.username.is_empty() && !read.password.is_empty()).then(|| Login {
            username: Secret::new(read.username),
            password: Secret::new(read.password),
            cookies: read.cookies.filter(|c| !c.is_empty()).map(Secret::new),
            signed_in_at: read.signed_in_at,
            used_at: read.used_at,
            home: read.home,
        })
    }
}

/// The sign-ins, one per profile and practice.
pub struct LoginStore {
    vault: Vault,
}

impl LoginStore {
    /// The store every command uses: the vault of `piekstra.ecw`, or with
    /// [`KEYCHAIN_SERVICE_ENV`] a test's.
    pub fn open() -> Result<LoginStore, CliError> {
        let vault = match service_override(service_env().as_deref()) {
            None => Vault::for_binary(BIN)?,
            Some(_) => {
                let dir = test_vault_dir()?;
                Vault::new(
                    TestFileKeys {
                        dir: dir.join("test-keys"),
                    },
                    dir,
                )
            }
        };
        Ok(LoginStore { vault })
    }

    /// A store over `vault`: the tests' in-memory one.
    pub fn with_vault(vault: Vault) -> LoginStore {
        LoginStore { vault }
    }

    /// The sign-in stored for the profile at the practice, `None` when none
    /// is. An entry this ecw cannot read is an error naming the profile and
    /// the command that removes it, never what it holds.
    pub fn get(&self, profile: &ProfileName, org: &str) -> Result<Option<Login>, CliError> {
        let Some(raw) = self
            .vault
            .get(&entry(profile, org))
            .map_err(|e| remedied(e, profile, org))?
        else {
            return Ok(None);
        };
        let read: EntryIn = serde_json::from_str(raw.expose()).map_err(|_| unreadable(profile, org))?;
        Login::from_entry(read)
            .map(Some)
            .ok_or_else(|| unreadable(profile, org))
    }

    /// The sign-in, for a command that reads the portal: none stored is
    /// exit 3, with the command that stores one.
    pub fn load(&self, profile: &ProfileName, org: &str) -> Result<Login, CliError> {
        self.get(profile, org)?.ok_or_else(|| {
            CliError::Auth(format!("no sign-in is stored for profile `{profile}` at `{org}`"))
                .because(Reason::NoCredential)
                .with_remedy(format!(
                    "{BIN} auth login --profile {profile} --org {org} --username <NAME> --stdin"
                ))
        })
    }

    pub fn put(&self, profile: &ProfileName, org: &str, login: &Login) -> Result<(), CliError> {
        self.vault
            .put_json(&entry(profile, org), &login.entry())
            .map_err(|e| remedied(e, profile, org))
    }

    /// Whether there was a sign-in to remove. Reads no keychain item.
    pub fn delete(&self, profile: &ProfileName, org: &str) -> Result<bool, CliError> {
        self.vault.delete(&entry(profile, org))
    }

    /// The practices the profile has a sign-in stored for, from the vault's
    /// entry names alone. Reads no keychain item.
    pub fn orgs_of(&self, profile: &ProfileName) -> Result<Vec<String>, CliError> {
        let prefix = format!("{profile}/");
        Ok(self
            .vault
            .names()?
            .into_iter()
            .filter_map(|n| n.strip_prefix(&prefix).map(str::to_string))
            .filter(|rest| !rest.contains('/'))
            .collect())
    }

    /// The profiles with a sign-in stored for the practice. Reads no
    /// keychain item.
    pub fn profiles_at(&self, org: &str) -> Result<Vec<String>, CliError> {
        let suffix = format!("/{org}");
        Ok(self
            .vault
            .names()?
            .into_iter()
            .filter_map(|n| n.strip_suffix(&suffix).map(str::to_string))
            .filter(|p| !p.contains('/'))
            .collect())
    }

    /// Remove every sign-in and the vault's key (`auth reset`). How many
    /// entries were removed.
    pub fn clear(&self) -> Result<usize, CliError> {
        self.vault.clear()
    }
}

/// The vault's key as an owner-only file, for the tests and the smoke run
/// alone ([`KEYCHAIN_SERVICE_ENV`]): each `ecw` a test runs is a new process
/// on a freshly built binary, which a keychain item would make ask for
/// approval.
struct TestFileKeys {
    dir: PathBuf,
}

impl TestFileKeys {
    fn path(&self, account: &str) -> PathBuf {
        self.dir.join(account.replace(['/', '\\'], "_"))
    }
}

impl KeyStore for TestFileKeys {
    fn get(&self, account: &str) -> Result<Option<Secret>, CliError> {
        match std::fs::read_to_string(self.path(account)) {
            Ok(v) => Ok(Some(Secret::new(v))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(CliError::Keychain(format!("reading the test key: {e}"))),
        }
    }

    fn set(&self, account: &str, value: &Secret) -> Result<(), CliError> {
        crate::fsutil::write_private(&self.path(account), value.expose().as_bytes())
    }

    fn delete(&self, account: &str) -> Result<bool, CliError> {
        match std::fs::remove_file(self.path(account)) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(CliError::Keychain(format!("removing the test key: {e}"))),
        }
    }
}

/// The vault entry of a profile's sign-in at a practice.
fn entry(profile: &ProfileName, org: &str) -> String {
    format!("{profile}/{org}")
}

/// The vault's errors with ecw's own commands as their remedies.
fn remedied(e: CliError, profile: &ProfileName, org: &str) -> CliError {
    match e.remedy() {
        Some(vault::REMEDY_DELETE_ENTRY) => e
            .with_remedy(format!(
                "{BIN} auth logout --profile {profile} --org {org}, then sign in again"
            ))
            .because(Reason::CredentialUnreadable),
        Some(vault::REMEDY_CLEAR) => e.with_remedy(format!(
            "{BIN} auth reset removes every stored sign-in and the key; then sign in again"
        )),
        _ => e,
    }
}

fn unreadable(profile: &ProfileName, org: &str) -> CliError {
    CliError::Keychain(format!(
        "the sign-in stored for profile `{profile}` at `{org}` is not the shape this ecw writes"
    ))
    .because(Reason::CredentialUnreadable)
    .with_remedy(format!(
        "{BIN} auth logout --profile {profile} --org {org}, then sign in again"
    ))
}

/// Whether [`KEYCHAIN_SERVICE_ENV`] points the store elsewhere: a test or
/// the smoke run.
pub fn hermetic() -> bool {
    service_override(service_env().as_deref()).is_some()
}

/// A test's vault: under `$XDG_CONFIG_HOME/ecw`, which must be set, so a test
/// never opens the owner's `~/.config/ecw/vault`.
fn test_vault_dir() -> Result<PathBuf, CliError> {
    match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        Some(base) => Ok(PathBuf::from(base).join(BIN).join("vault")),
        None => Err(CliError::Usage(format!(
            "{KEYCHAIN_SERVICE_ENV} is for tests and goes with XDG_CONFIG_HOME, so a test's vault is never the \
             owner's"
        ))),
    }
}

/// The variable's value. One that is not UTF-8 still counts as set, so it
/// never falls back to the real service.
fn service_env() -> Option<String> {
    std::env::var_os(KEYCHAIN_SERVICE_ENV).map(|v| v.to_string_lossy().into_owned())
}

/// A blank value names no service.
fn service_override(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pk_cli_auth::vault::MemoryKeys;
    use std::sync::Arc;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ecw-session-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn home() -> ProfileName {
        ProfileName::parse("home").unwrap()
    }

    fn dummy() -> Login {
        Login {
            username: Secret::new("dummy-user"),
            password: Secret::new("dummy-password"),
            cookies: Some(Secret::new("JSESSIONID=dummy")),
            signed_in_at: Some("2026-01-02T03:04:05Z".into()),
            used_at: None,
            home: None,
        }
    }

    #[test]
    fn a_blank_service_names_none() {
        assert_eq!(service_override(None), None);
        assert_eq!(service_override(Some("  ")), None);
        assert_eq!(
            service_override(Some("piekstra.ecw.hermetic-tests")),
            Some("piekstra.ecw.hermetic-tests")
        );
    }

    /// One entry per profile and practice; nothing stored reads no key, and
    /// no secret is on disk in the clear.
    #[test]
    fn each_profile_and_practice_has_its_own_entry() {
        let dir = temp_dir("entries");
        let keys = Arc::new(MemoryKeys::new());
        let store = LoginStore::with_vault(Vault::new(keys.clone(), &dir));
        let work = ProfileName::parse("work").unwrap();
        assert!(store.get(&home(), "clinic").unwrap().is_none());
        assert_eq!(keys.reads(), 0, "nothing stored, nothing read");
        assert_eq!(entry(&home(), "clinic"), "home/clinic");

        store.put(&home(), "clinic", &dummy()).unwrap();
        let read = store.get(&home(), "clinic").unwrap().unwrap();
        assert_eq!(read.username.expose(), "dummy-user");
        assert_eq!(read.password.expose(), "dummy-password");
        assert_eq!(read.cookies.as_ref().map(Secret::expose), Some("JSESSIONID=dummy"));
        assert!(store.get(&work, "clinic").unwrap().is_none());
        assert!(store.get(&home(), "other").unwrap().is_none());
        assert_eq!(store.orgs_of(&home()).unwrap(), vec!["clinic".to_string()]);
        assert_eq!(store.profiles_at("clinic").unwrap(), vec!["home".to_string()]);

        for file in std::fs::read_dir(&dir).unwrap() {
            let path = file.unwrap().path();
            if path.is_dir() {
                continue;
            }
            let text = String::from_utf8_lossy(&std::fs::read(path).unwrap()).into_owned();
            assert!(!text.contains("dummy-password") && !text.contains("JSESSIONID"));
        }
        assert!(store.delete(&home(), "clinic").unwrap());
        assert!(!store.delete(&home(), "clinic").unwrap());
        assert!(store.load(&home(), "clinic").err().unwrap().is_auth());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_unreadable_entry_is_named_not_quoted() {
        let dir = temp_dir("unreadable");
        let vault = Vault::new(MemoryKeys::new(), &dir);
        vault
            .put("home/clinic", &Secret::new(r#"{"token":"dummy_secret"}"#))
            .unwrap();
        vault
            .put("work/clinic", &Secret::new(r#"{"username":"","password":"x"}"#))
            .unwrap();
        let store = LoginStore::with_vault(vault);
        for name in ["home", "work"] {
            let e = store.get(&ProfileName::parse(name).unwrap(), "clinic").err().unwrap();
            assert_eq!(e.reason(), Some(Reason::CredentialUnreadable), "{name}");
            assert!(!e.to_string().contains("dummy"), "{e}");
            assert!(
                e.remedy()
                    .unwrap()
                    .contains(&format!("auth logout --profile {name} --org clinic")),
                "{e}"
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
