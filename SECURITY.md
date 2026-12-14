# Security

Report a vulnerability privately through GitHub's "Report a vulnerability"
(Security tab), not in an issue.

## What ecw touches

- Contacts no server except GitHub, for `self-update`; the configured
  practice portals, each only under its own root
  (`https://<host>.ecwcloud.com/portal<N>`, on eClinicalWorks' domains
  alone, checked when the practice is added and again before every
  request); and, for `orgs check` only, healow's public list of practices
  (no credential sent). Redirects are followed one hop at a time and only
  on the portal.
- Sends to the portal: GET requests, and the posts the portal's own pages
  send: to sign in (the user name, and the password encrypted as the page
  encrypts it), to request and build the health record, and to list
  documents, each with the page's CSRF token.
  `ecw api` is held to GET, under the portal's root, checked before
  anything is sent.
- Stores one vault entry per profile and practice, `<storage name>/<org>`: the
  user name, the password, the session's cookies, the path of the page the
  sign-in landed on, and two times. Beside them is what came of the last try of
  the password when it did not sign in: why, when, and a random id of that
  password, neither the password nor a hash of it. The vault
  (`pk_cli_auth::vault`) is encrypted owner-only files under
  `~/.config/ecw/vault/`, with one key in the keychain (service
  `piekstra.ecw`, account `vault-key`). A secret never goes on a command
  line or into a log, and no error quotes an answer's body.
- The config file (`0600`) holds the profile names, their storage names and the practices'
  portal addresses: no secret, no user name, no record.
  The first storage name written to it leaves a copy of the file as it was
  beside it, `config.json.before-storage-names` (`0600` too), for going back to
  a release before; it holds the same kind of content.
- A release build keeps the vault's key only in the keychain. The tests' key in a
  file (`ECW_TEST_KEYS`) is in a build with the feature `test-keys` alone, which
  no release has: `make smoke` checks that the binary does not hold the variable.
- Every write and removal of a sign-in holds one lock,
  `~/.config/ecw/token-refresh.lock`. A sign-in again reads the stored one again
  under it, and one for another account is refused with nothing sent.
- The stored password is not sent again by itself once the portal refuses it,
  says that the account is locked or asks for another step, and after a try with no readable answer only
  once more, 15 minutes later. A failure before the password
  goes out, or a 429 or 5xx in answer to it, does not judge the password, and a
  later command sends it again. A failure on the pages read after the portal
  takes it counts as no readable answer.
- `auth logout` removes the sign-in it names, and `profiles remove` the
  profile's sign-ins at the practices in this config. Neither needs the vault
  key. A sign-in at a practice only another config has stays until `profiles
  leftovers --remove`. With the keychain out of reach both stop with nothing removed. `auth
  reset` removes every sign-in and the vault key, for every `--config`, since
  all of them share the vault. `profiles leftovers` lists what is kept under a
  storage name that no profile in the config has, and `--remove` deletes it
  after asking. The portal is not told of a removal.
- A keychain dialog that is denied stops `auth login` before the password is
  read, with nothing changed. While it is open, the command waits at a
  terminal; without one it waits 60 seconds and ends with exit 3
  (`key_not_read`), nothing changed.

## What ecw never does

- Changes anything at the practice beyond this: downloading a published
  document (`documents download`, `records export`) marks it read on the
  portal, as the portal's own download does. No message, payment, form or
  setting.
- Sends a record or its contents anywhere but stdout, a file or directory
  you name, or, for `documents download` without `-o`, the current
  directory.
- Takes a password on the command line.

## Tests

`ECW_KEYCHAIN_SERVICE` (tests and `make smoke` only) moves the vault under
`$XDG_CONFIG_HOME`, its key that service's keychain item; with `ECW_TEST_KEYS`,
in a build with the feature `test-keys` alone, the key is a file there, so no
test reads or writes the keychain, and `ECW_TEST_PORTAL_ROOT` points every practice at a server
on this machine; both are ignored unless that variable is set, and the
portal override accepts only a loopback address.
