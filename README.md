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

Every command that uses a sign-in takes `--profile` (or `ECW_PROFILE`) and
`--org` (or `ECW_ORG`). Neither has a default, and a lone profile or
practice is never picked for you.

## What needs a person, and how long a sign-in lasts

- Making the portal account, and its user name and password, is yours.
- `ecw auth login` needs nothing more. It stores the user name and password
  in ecw's vault with the session, and when the portal ends the session
  (portal sessions last minutes to hours), the next command signs in again
  by itself. A sign-in therefore lasts until the password changes or the
  portal locks the account.
- If the portal ever answers a sign-in with a step for a person (a code, new
  terms to accept), ecw stops with exit 3 and says so; do that step on the
  portal's own page, then sign in again.
- Several failed sign-ins lock a portal account. ecw signs in again at most
  once per command and stops on a refused password.

## Commands

| Command | What it does |
|---|---|
| `profiles list\|add\|remove` | The logins (`profile-list/v1`). Removing one removes its stored sign-ins |
| `orgs list\|add\|remove` | The practices, each by its portal (`org-list/v1`) |
| `orgs check <NAME\|URL>` | The practice's name and code from its portal, and whether its patient API is on (`org-check/v1`) |
| `auth login\|status\|logout\|reset` | The stored sign-in per profile and practice |
| `patients list` | The login's patient, under an id ecw derives from the health record's patient identifier (`patient-list/v1`) |
| `records export --ndjson [--since D]` | The health record (C-CDA) and every published document, each a `DocumentReference` with its `Binary`, as `records-stream/v1` |
| `documents list` | The health record and the published documents, newest first (`document-list/v1`); `--since`, `--until`, `--limit`. With `--since` or `--until`, only published documents |
| `documents download <ID> [-o <FILE>\|-]`, `--all [-o <DIR>]` | Save one (without `-o`, under its own name here; `-` for stdout), or every one (`document-download/v1`, `document-download-batch/v1`); alias `get` |
| `api GET <PATH>` | One read on the portal as the profile; the answer as the portal sends it |
| `config path\|show`, `info`, `completions`, `self-update` | As in every family CLI |

`--json` gives one JSON document per command. Exit codes: 0 ok, 2 usage,
3 sign-in, 4 not found, 5 the portal, 6 confirmation needed.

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

## License

Copyright (C) 2026 Caleb Piekstra. Licensed under the GNU Affero General Public License,
version 3 only (AGPL-3.0-only); see LICENSE.
