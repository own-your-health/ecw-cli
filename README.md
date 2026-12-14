# ecw

Unofficial; not affiliated with or endorsed by eClinicalWorks or healow.

`ecw` signs in to a medical practice's eClinicalWorks patient portal as you
and reads your own records there, for
[medrec](https://github.com/own-your-health/medrec-cli) (`medrec import
--from ecw`) or for files you keep yourself: the health record the portal
offers as a C-CDA document, and the documents the practice published to the
portal. It is read-only: it sends GET requests, and the posts the portal's
own pages send to sign in, build the health record and list documents.
Downloading a document marks it read on the portal, as the portal's own
download does; nothing else it does changes anything at the practice.

## Who it is for

Anyone whose practice runs its patient portal on eClinicalWorks (eCW). The
portal's address looks like `https://<something>.ecwcloud.com/portal<number>/`,
and the practice's website links it as "Patient Portal". The healow app
signs in with the same account.

You need:

- the portal account's user name and password. A portal that only lets you
  sign in with a code texted to your phone needs a user name and password
  set up first: on the portal's sign-in page, "Enroll Now" creates an
  account, or the practice's front desk can send an invitation;
- macOS (the release builds are tested there) or Linux, where the vault's
  key goes into the desktop's Secret Service keyring.

## Why a portal, not the API

eClinicalWorks offers patients a standard FHIR API through healow, but each
practice decides whether to turn it on, and many have not. `ecw orgs check`
tells you which applies to your practice: it reads the portal's sign-in page
and healow's public list of practices with the API on. `ecw` reads the
portal, which every eCW practice with a portal has. A healow-API route for
practices that have it turned on is planned; `docs/registration.md` covers
what it needs.

## The site's terms

eClinicalWorks' portal Terms of Use forbid using "any deep-link,
page-scrape, robot, spider, or other automatic device, program, algorithm or
methodology" to access the portal, and forbid reverse engineering it. `ecw`
is such a program. In plain words: using it can breach those terms, and
eClinicalWorks may end the account's online access if it does. Read the
terms (linked from the portal's sign-in page) and decide for yourself before
using it.

## Install

From a release (macOS arm64 or x86_64, Linux x86_64):

```sh
gh release download --repo own-your-health/ecw-cli --pattern "ecw-$(uname -m | sed s/arm64/aarch64/)-apple-darwin.tar.gz"
tar -xzf ecw-*.tar.gz && mv ecw ~/.local/bin/
```

From source: `make install` (Rust 1.89 or later).

`ecw self-update` moves to the latest release.

## Quick start

```sh
# 1. A profile per person's portal account, named as you like.
ecw profiles add adult1

# 2. The practice, by its portal's sign-in page (your own name for it).
ecw orgs add clinic --portal https://example.ecwcloud.com/portal12345/jsp/100mp/login_otp.jsp
ecw orgs check clinic            # what the portal says about the practice

# 3. Sign in. The password comes from stdin, an environment variable,
#    1Password, or a prompt; never from the command line.
ecw auth login --profile adult1 --org clinic --username <USER NAME>
#    or: op read op://Vault/Item/password | ecw auth login ... --stdin
#    or: ecw auth login ... --username-op op://Vault/Item/username --op op://Vault/Item/password

ecw auth status --profile adult1 --org clinic

# 4. Read.
ecw documents list --profile adult1 --org clinic
ecw records export --profile adult1 --org clinic --ndjson > records.ndjson
#    or straight into medrec: medrec import --from ecw ...
```

Every command that uses a sign-in takes `--profile` and `--org`. Neither has a
default, no environment variable names one, and a lone profile or practice is
never picked for you.

## What needs a person, and how long a sign-in lasts

- Making the portal account, and its user name and password, is yours.
- `ecw auth login` needs nothing more. It stores the user name and password
  in ecw's vault with the session, and when the portal ends the session
  (portal sessions last minutes to hours), the next command signs in again
  by itself. A sign-in therefore lasts until the password changes or the
  portal locks the account.
- If the portal ever answers a sign-in with a step for a person (a code, new
  terms to accept), ecw stops with exit 3 and says so. Do that step on the
  portal's own page and, once it asks for nothing more, sign in again. If it
  asks for a code each time, turn that off there first, or read the account on
  that page.
- Several failed sign-ins lock a portal account, so ecw stops sending the stored
  password by itself once the portal refuses it, says that the account is locked,
  asks for another step, or twice in a row gives no readable answer (the second time at least 15 minutes
  after the first). Commands are exit 3 then. A rate limit, a server error or no
  connection before the portal takes the password does not count; one on the
  pages read after it counts as no readable answer. `auth status` says what happened. `auth login --overwrite` stores the
  account's current password and goes on; `auth retry` sends the stored one once
  more.

## Commands

| Command | What it does |
|---|---|
| `profiles list\|add\|rename\|remove\|leftovers` | The logins, and what is kept that no profile has (`profile-list/v1`, `profile-change/v1`, `profile-leftovers/v1`, `profile-leftover-removed/v1`). Removing one removes its sign-ins at the practices in this config |
| `orgs list\|add\|remove` | The practices, each by its portal (`org-list/v1`) |
| `orgs check <NAME\|URL>` | The practice's name and code from its portal, and whether its patient API is on (`org-check/v1`) |
| `auth key` | read the vault's key past every cache and say whether macOS asked (auth-key/v1); no profile. Run it once at the screen after an install or an update and choose "Always Allow"; `--no-dialog` then checks, exit 0 when the next read raises no dialog, exit 3 when it would |
| `auth login\|status\|retry\|logout\|reset` | The stored sign-in per profile and practice. `status --json` has in `password_block` the last try of the stored password that did not sign in (`reason`, `at`, and `again_at` where a command may try once more). `authenticated` is false while that holds the password back; after `again_at` it does not. `retry` asks, then sends it once more (`auth-retry/v1`). With nothing to retry it sends nothing, is exit 0 and prints `"sent": false`; `signed_in` then says only that a sign-in is stored, not that the password was accepted |
| `patients list` | The login's patient, under an id ecw derives from the health record's patient identifier (`patient-list/v1`) |
| `records export --ndjson [--since D]` | The health record (C-CDA) and every published document, each a `DocumentReference` with its `Binary`, as `records-stream/v1` |
| `documents list` | The health record and the published documents, newest first (`document-list/v1`); `--since`, `--until`, `--limit`. With `--since` or `--until`, only published documents |
| `documents download <ID> [-o <FILE>\|-]`, `--all [-o <DIR>]` | Save one (without `-o`, under its own name here; `-` for stdout), or every one (`document-download/v1`, `document-download-batch/v1`); alias `get` |
| `api GET <PATH>` | One read on the portal as the profile; the answer as the portal sends it |
| `config path\|show`, `info`, `completions`, `self-update` | As in every family CLI |

`--json` gives one JSON document per command.

| Exit code | When |
| --- | --- |
| 0 | ok |
| 1 | other errors. `auth retry` when another command tried or stored a password while it was asking (`error.reason` is `password_state_changed`; nothing was sent). From the keychain: the vault's key is lost (`ecw auth reset`), what is stored does not read (`ecw auth logout`), or the key was not given: its dialog was denied, or the keychain is locked with nobody to ask (`error.reason` is `key_not_read`; nothing is lost, so run the command again and allow it), for every command but `auth key`. At a terminal the command waits while the dialog is open; without one it waits 60 seconds and is exit 3 (`key_not_read`): do not run it again at once, since each run raises another dialog; answer it, or run `ecw auth key` at the screen. `ECW_KEYCHAIN_WAIT` sets another wait in seconds, `0` for none |
| 2 | usage |
| 3 | no sign-in is stored, or the portal refused it or asks for a person. `error.reason` is `password_refused`, `account_locked`, `password_needs_person` or `password_outcome_unknown` when an earlier try of the stored password stops this command: nothing was sent. The first three are also the reasons when this command's own try, or `auth login`, gets that answer. `account_mismatch`: the profile was signed in as another account while the command ran; nothing was sent. Also `auth key` without the key (`error.reason` is `key_not_read`: a denied dialog, `--no-dialog` when one is needed, `--wait` ran out), `profiles leftovers --no-dialog` when a dialog is needed, its `--wait` run out, and any read of the key without a terminal past its wait |
| 4 | not found |
| 5 | The portal or the network failed; the keychain is out of reach (`error.reason` is `keychain_unreachable`: the process outlived its login session, or runs with another HOME); or another ecw held the lock on the stored sign-ins for too long. After that last one `auth logout` has deleted the sign-in: run it again to finish |
| 6 | a command that asks first (`auth retry`, `auth reset`, `profiles remove`, `profiles leftovers --remove`) without a terminal to ask on and without `--force` |

A key that was not given is exit 1 from every command but `auth key`, and exit 3
from `auth key` (cli-common's `auth key` contract, DESIGN.md §1.4). A script that
must tell "allow the keychain's dialog" from "sign in again" reads
`error.reason`: `key_not_read` is the dialog, whatever the exit code.

`records export --ndjson` that fails before its stream begins prints the error
line, then its `--json` error document (`{"error": {code, message, reason?,
remedy?}}`) as the last line of stderr, so medrec reads why; stdout stays empty.

The health record is what the portal's "Personal Health Record" page
offers: the practice's summary of problems, medications, allergies, results,
vital signs, immunizations, procedures and the rest, as one C-CDA document.
`ecw` passes it on whole; it does not read the record's contents. The
portal's own visit notes, messages and statements are not exported.

## Where things are kept

- Config (`ecw config path`): the profiles and the practices' portal
  addresses. No secret, user name or record.
- Vault: `~/.config/ecw/vault/`, one encrypted owner-only file per profile
  and practice holding the user name, password and session cookies, sealed
  with one key in the OS keychain (`piekstra.ecw`, item `vault-key`). A new
  build of ecw asks the keychain once.
- `ecw` sends the password only to the configured portal's host on
  eClinicalWorks' domains, and the cookies only to that portal.

### Profiles

What ecw keeps for a profile is a sign-in per practice, the vault entry `<storage name>/<practice>`.

A storage name is a profile's own and never changes: the name the profile was
added with, or for one added since `profiles rename` came, that name and 16
random hex digits (`storage_name` in the config). So a profile removed and
added again, or a config made anew, starts signed out.

`profiles leftovers` lists what is kept that no profile in this config has, and
`--remove <STORAGE_NAME>` deletes one after asking. Another `--config` of yours
may still use a listed one.

`medrec refresh` finds a source's login by the profile's name. After a rename,
bind the source again: `medrec --profile <FOLDER> refresh add --source <ID>
--provider-profile <NEW NAME>`.

A command signs in again under a lock and reads the stored sign-in again there,
so it takes the session another command stored meanwhile, and a new password.
After a read it stores the time of the read, and the cookies while the stored
ones are those it read: not over another command's newer session, not over
another sign-in, and not for a profile that was removed meanwhile; then it says
nothing. When storing fails for another reason, such as a lock held too long, the
command goes on with a warning.

`profiles remove` removes the profile's sign-ins at the practices in this
config. One stored through another `--config`, at a practice this one does not
have, stays: the command says so, and `profiles leftovers` lists it.

### Upgrading

To 0.3.0 (cli-common v0.57.0, medical-common v0.6.21), nothing to do for
sign-ins. Scripts change where they relied on one of these:

- `auth reset` is cli-common's: `auth-reset/v1` counts what went as
  `entries_removed`, and as `sessions_removed`; `removed` is gone. It gives
  `ended_at_provider: false` too, and `entries_of_no_profile` where the names
  read without a dialog.
- A command that nobody watches no longer waits for ever for the keychain:
  without a terminal it ends after 60 seconds with exit 3 (`key_not_read`). Do
  not run it again at once, since each run raises another dialog: answer it, or
  run `ecw auth key` at the screen and choose Always Allow. `ECW_KEYCHAIN_WAIT`
  sets another wait in seconds, `0` for none.
- A missing, unknown or malformed `--profile` has a reason in the JSON error:
  `profile_required`, `profile_unknown`, `profile_invalid`. Exit 2, as before.
- `ECW_KEYCHAIN_SERVICE` no longer puts the vault's key in a file: in a release
  build that service's key is a keychain item.
- New: `auth key`, and the error document at the end of stderr of an export
  that failed before its stream began.

Going back: the first `profiles add` or `rename` of this release keeps the
config as it was, in `config.json.before-storage-names`. To return to 0.2.0,
install it and put that file in the place of `config.json`. Profiles added
since are not in it.

From 0.1.x:

Nothing to do for sign-ins: the profiles you have keep their names,
sign-ins and settings. Scripts change where they relied on one of these:

- `ECW_PROFILE` is not read. Pass `--profile`.
- `profiles add` and `profiles remove` print `profile-change/v1`.
- `profiles add` of a configured profile is exit 2 (it was 0), and `profiles
  remove` of one that is not is exit 2 (it was 4). A setup step that may run
  twice checks `profiles list --json` first.
- `profiles remove` removes the sign-ins at the practices in this config, and
  says when one stays. It removed every one of the profile's.
- A keychain that is out of reach (the process outlived its login session, or
  runs with another HOME) is exit 5 (it was 1), with `error.reason`
  `keychain_unreachable`. A vault key that was not given is exit 1 as before,
  now with `error.reason` `key_not_read`.
- `ECW_ORG` is not read either. Pass `--org`.
- `auth login` asks the keychain before it reads the password.
- `error.reason` for a refused password is `password_refused` (it was
  `credential_refused`), and for a locked account `account_locked` (it had none).
  Both stay exit 3, from `auth login` too.
- A sign-in that lands on a page other than the dashboard, with no dashboard
  after it, is exit 3, `password_needs_person`. It was taken for a sign-in.
- `records export` ends incomplete and `documents download --all` stops, both
  with exit 5, when ecw cannot sign in again partway for another reason than a
  refusal (a server error, no connection). They skipped what was left and were
  exit 0.
- `auth status --json`: `authenticated` and `renews_itself` are false while the
  stored password is held back. They were true whenever a sign-in was stored.
- A read whose renewed sign-in could not be stored succeeds with a warning. It
  failed.
- A stored password that the portal refused, or that met a locked account, is not
  sent again by the next command. Each one sent it again, which could lock the account. Going back to v0.1.0
  does that again.

Going back to v0.1.0 works until a profile is added or renamed. After that
v0.1.0 refuses the config (exit 1, "was written by a newer version") and
changes nothing. Before going back, remove each profile added since and rename
each renamed one back, with this release. A profile removed for this is added
and signed in again there.

## License

Copyright (C) 2026 Caleb Piekstra. Licensed under the GNU Affero General Public License,
version 3 only (AGPL-3.0-only); see LICENSE.
