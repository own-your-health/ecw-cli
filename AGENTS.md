# AGENTS.md — ecw-cli

`ecw` reads a patient's own records from a medical practice's eClinicalWorks
patient portal, for medrec (`medrec import --from ecw`). Rust, on cli-common
(`pk-cli-*`) and medical-common (`pk-med-*`), pinned to tags.

## Layout

| File | What it owns |
|---|---|
| `src/cli.rs` | The command tree |
| `src/app.rs` | Dispatch; `profiles`, `orgs`, `config`, `info` |
| `src/orgs.rs` | Practices: the portal root, its checks, the healow list lookup |
| `src/check.rs` | `orgs check` |
| `src/password_guard.rs` | What came of the last try of the stored password, and whether a run may send it |
| `src/reauth.rs` | One renewal per run. Goes at the next cli-common pin |
| `src/portal.rs` | The portal client: sign-in handshake, cookies, signed-out detection |
| `src/auth.rs` | `auth *`, and `Reader`: reads that sign in again when a session ends |
| `src/session.rs` | The vault entries (the one seam that knows where secrets live) |
| `src/records.rs` | The health record and document requests, their parsing, the patient id, and the FHIR records stream |
| `src/read.rs` | `patients list`, `records export`, `documents list\|download` |
| `docs/api.md` | Every request, how it was learned, and the traps |

## Medical data rules

- Real records never reach tracked files, commits, pull requests or issues.
  Tests and fixtures are synthetic: invented values, invented scenarios.
- Field names, paths and codes the portal answers with are its contract and
  may appear in fixtures; which items, how many, dates, names and amounts
  never come from a real answer.
- No credential in argv or a log. The password reaches `ecw` by stdin, an
  environment variable, `op`, or a prompt.

## Profiles and practices

Every command that uses a sign-in needs `--profile` and `--org`
(`pk_med_records::require_profile`, medical-common DESIGN.md §1.1). There is no
default, no environment variable names one, and a lone one is never picked: a
missing one is exit 2 naming the configured ones.

The vault entry is `<storage name>/<org>` (`StoredProfile::storage()`), never the
profile's name, which a rename changes. Every write and removal of a sign-in
goes through `LoginStore::lock`, which is not re-entrant. A read stores its time
and cookies with `put_back` only, which changes the entry as it is stored then:
its session can be newer than the read's. `auth
login` stops with nothing changed when `held` returns an error: the keychain did
not give the key. `auth logout`, `profiles remove` and `auth reset` remove
without reading an entry and need no key; removing a leftover reads the key
first.

## The portal

Read `docs/api.md` before changing a request. Every failed sign-in counts toward
the portal's lock: never retry a refused sign-in without a person (only `auth
retry` does, after asking or with `--force`), and sign in again at most once per
command (`Reader`, `src/reauth.rs`), failed or not.

That sign-in runs inside `LoginStore::renew`, which reads the stored one again
under the lock. The stored password goes through `send_password` only
(`src/password_guard.rs`, which knows no portal): it is on record before it is
sent, and a try that did not sign in stops the next command. After a first try
with no readable answer a command sends it once more, 15 minutes later; a try
that was not judged stops nothing. `Client::sign_in` says what an answer means,
and takes only the dashboard for a session. A new answer of the portal is
`Unsigned::untried` only when it shows that the password was not judged.

## Tests are offline, always

`cargo test` and `make verify` reach no portal and no keychain:
`ECW_KEYCHAIN_SERVICE` makes the vault a test one with its key in a file,
and `ECW_TEST_PORTAL_ROOT` points every practice at the mock portal in
`tests/support` (127.0.0.1). Nothing a test runs opens a window or a
dialog.

`tests/profile_required.rs` has every command, with whether it needs a login
(pk-med-records' `command_tests!`). A new command is added to its table.
