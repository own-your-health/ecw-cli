# The eClinicalWorks patient portal, as ecw talks to it

What each request is, how it was learned, and the traps. Every value below
is the portal's contract (paths, field names); none is a person's.

## The portal

A practice's portal is `https://<host>.ecwcloud.com/portal<N>/`, where `<N>`
is the practice's portal number. `ecw` keeps that root (`Portal` in
`src/orgs.rs`) and sends nothing outside it. The sign-in page is
`<root>/jsp/100mp/login_otp.jsp`.

The sign-in page shows, without signing in:

- the practice's name, in its script: `strPracticeName = "<percent-encoded>"`;
- healow's practice code, six capital letters A to J, after "Practice Code";
- two ways in: "User Credentials" (user name and password) and "Using
  Mobile Phone" (a code texted to the phone on file). `ecw` uses the first.

## Signing in

Learned from the sign-in page's own script (`script/newLogin/newlogin_script.js`,
`loginOnclick` and `encryptDataWithLoginAESKey`) and checked against a live
portal on 2026-11-28 with a user name that does not exist.

1. `GET <root>/jsp/100mp/login_otp.jsp`. Sets `JSESSIONID`, `logintoken` and
   the gateway's `ApplicationGatewayAffinity` cookies. The page carries:
   - `<meta name="_csrf" content="…">`, a UUID;
   - the form `userCred`'s hidden `token` (a UUID) and `sessionvalue`.
2. `POST <root>/encreq`, body `action=getAesKeyForLogin`, header
   `X-CSRF-Token: <the _csrf value>`, the cookies from step 1. Answers JSON
   `{"LoginAESKeyHex": "…", "LoginAESIVHex": "…"}`: two 16-character
   strings.
3. The password is encrypted as the script does it: padded with spaces to a
   multiple of 16 characters (16 more when it already is one), then
   AES-128-CBC with no padding, the key and IV being the two strings' own
   characters as bytes (`CryptoJS.enc.Latin1.parse`, despite "Hex" in the
   names), then base64.
4. `POST <root>/jsp/100mp/login_otp.jsp`, form-encoded, the fields in the
   page's order: `nact=1`, `token`, `sessionvalue`, `password=` (empty),
   `UNCEnabled=false`, `passwordPM=<step 3>`, `timeZoneF`, `timeZoneCodeF`,
   `cellNo=0`, `homeNo=0`, `emailId=0`, `resendClickCount=1`,
   `invalidCodeClickCount=1`, `otpPhone=`, `loginUser=<user name>`,
   `redirect=`, `experienceLoginDifficulty=false`,
   `incrementalLockActive=false`.

The answer is a 302:

| `Location` | Meaning | ecw |
|---|---|---|
| `…/jsp/jspnew/template.jsp?templateUrl=loginfailed` | User name or password refused (seen live) | exit 3, `password_refused` |
| `…/template.jsp?templateUrl=locked` | Locked after failed sign-ins (from the script) | exit 3, `account_locked` |
| the sign-in page | Not signed in | exit 5 |
| anywhere else | ecw follows it on the portal. Landing on `<root>/jsp/jspnew/dashboard.jsp` is a sign-in (seen live). After any other page ecw reads the dashboard: one that answers is a sign-in too | stored, or exit 3, `password_needs_person` |

What an answer to step 4 says of a stored password:

| Answer | Next command |
|---|---|
| `loginfailed` | does not send it (`refused`) |
| `locked` | does not send it (`locked`) |
| a page that is not the dashboard, and the dashboard read after it shows no session | does not send it (`needs_person`): a code, new terms or a new password. No such step has been seen; the portal sends whoever has no session to the sign-in page |
| none after the request went out or for the page it leads to, the sign-in page, another answer with no redirect, or a 429, a 5xx or no answer for the dashboard read | sends it once more after 15 minutes, then no more (`outcome_unknown`) |
| 429, a 5xx, no connection, a failure in steps 1 to 3 | sends it: the password was not judged |

Within one command the first sign-in that fails is the last: every later request
of the command gets that failure, and nothing more is sent. An export ends
incomplete there.

A good sign-in lands on `<root>/jsp/jspnew/dashboard.jsp`; ecw keeps that
path as the sign-in's home page (`auth status` shows it).

## Sessions

The session is the `JSESSIONID` cookie (with `logintoken` and the gateway's
affinity cookie). ecw keeps the cookies in the vault and writes them back
after a read, only over those the run read before, and no more in a run once
another process held the lock past the wait. An ended session answers a
page with a redirect to the sign-in page; ecw then signs in again once with the
stored password, under its lock and within 60 seconds, and repeats the read. When
another command has signed in meanwhile, it reads with that session instead.

The sign-in page itself always shows the sign-in form, signed in or not,
so a read of it (or of `/`) looks like an ended session every time. Read a
signed-in page instead.

## Reading

Every signed-in page carries `<meta name="_csrf" content="…">`; the pages'
scripts send it as `X-CSRF-TOKEN` on each post, with
`Content-Type: application/x-www-form-urlencoded`. The pages can also
encrypt whole requests (`security.js`, when the session's
`isEnableFullRequestEncryption` is on); plain requests are accepted when it
is off, as it was on the portal checked.

### The health record (C-CDA)

The "Personal Health Record" page, `jsp/jspnew/phrRequest.jsp`, runs three
steps; ecw runs them in its order:

1. `POST jsp/jspnew/requestPHR.jsp`, body
   `q=PHR&fromDate=undefined&toDate=undefined` (the script's variables are
   undefined when no dates are chosen, and go as the word). Answers an id;
   `-999` when the session has timed out; `corrupt` when there is no health
   record data (ecw: exit 4).
2. `POST jsp/jspnew/renderPHR.jsp`, body `fromDate=&toDate=`. Builds the
   record for the session and answers its HTML view.
3. `GET jsp/jspnew/downloadPHR.jsp` ("Download CCDA"): the record as a C-CDA
   XML document (`<ClinicalDocument>`), sent as
   `application/octet-stream`.

**Trap:** step 3 answers 200 with an empty body until steps 1 and 2 have run
on the session. ecw requires a `<ClinicalDocument>` and stops otherwise.

**Trap:** the three steps share state on the session. If the session ends
partway (a time-out, or a browser sign-in to the same account), ecw signs
in again and the step it was on runs on a new session where the earlier
steps never ran, so the download is empty. ecw then runs all three again,
once, on the new session, without another sign-in.

The patient's identifier is the C-CDA's `recordTarget/patientRole/id` with
an `extension`: the practice's own id for the patient, with its `root`.
ecw never emits it. ecw skips an `id` whose `root` is the Social Security
number OID (`2.16.840.1.113883.4.1`). The patient's id in the stream,
`patients list` and `--patient` is derived from it (health-records/v1
§1.3): `e` and the first 24 hex digits of SHA-256 over `ecw-patient`,
the portal's path (`/portal<N>`, the practice's portal number), the
identifier's `root` and its `extension`, each written as its length, a
colon and itself. The portal number keeps two practices' ids apart whatever
`root` eClinicalWorks writes, and the host is left out, so a move of the
portal to another host keeps the id. It names the person at the practice,
so every login that sees the same record gets the same id. This derivation
is persisted identity: a change files every patient again.

### Documents

The "Documents" page, `jsp/jspnew/dmportal.jsp`, lists the files the
practice published to the portal in a grid:

- `POST jsp/jspnew/dmportalJson.jsp`, body
  `_search=false&nd=<ms>&rows=<N>&page=<P>&sidx=&sord=desc` (jqGrid's).
  Answers `{"page","total","records","rows":[{"id","cell":[…]}]}` (`total`
  is the page count; ecw reads every page, and with no `total` keeps going
  while a page is full), the cells
  in the page's column order: `docid`, `customname` (the name shown),
  `filename`, `docname` (the stored file), `publishDate` (`MM/DD/YYYY`),
  two buttons, `path`, `type`, `documentread`, a mobile view. With no
  documents it answers `{"rows":[]}`. ecw reads either cells or named
  fields, and a row with neither `docid` nor `docname` is an error rather
  than a shorter list.
- `GET ftpdataservlet?action=downloadDMPortal&dirpath=<path>&filename=<docname>&publishdate=<publishDate>&docid=<docid>&customName=<customname>`:
  the file. The page reloads the grid after a download, which marks the
  document read (`documentread`): the one thing a read changes. ecw checks
  the bytes against the type the stored file's name declares
  (`verify_download`); a 200 that is an error page is skipped as
  `verify_failed`, a failed request as `upstream`.

## What ecw emits

`records export --ndjson` writes records-stream/v1 with `method: portal`:

| Resource | From |
|---|---|
| `Organization` `ecw-<org>` | the configured practice; its name from the dashboard's `strPracticeName` |
| `Patient` | the derived id, nothing else: the record itself holds the details |
| `DocumentReference` `ccda` and `Binary` `ccda` | the C-CDA: LOINC 34133-9, format `urn:hl7-org:sdwg:ccda-structuredBody:2.1`, `date` its `effectiveTime`'s day, category `health record` |
| `DocumentReference` and `Binary` `doc-<docid>` | each published document: `date` its publish date, category the portal's type (`document` when none), typed by its file's bytes |

Every resource carries `meta.source` `ecw:portal`, a `meta.tag`
(`mapped-from-patient-portal`) and `meta.lastUpdated`. A document and its
Binary are dated by the date the document carries (the C-CDA's
`effectiveTime`, a published document's publish date), as that day at
`00:00:00Z`. The Organization and Patient, and a document without a date,
take the pull's time. `--since` bounds the published documents by publish
date. The health record, the Organization and the Patient are always
written; the header lists the last two in `since_unbounded`.

A document the portal will not serve is a skip in the trailer, not a failed
export. A sign-in that fails partway ends the export with an incomplete
trailer: a run tries one sign-in at most.

## Traps

- **`pwdStore` is outside the form.** The script copies the plain password
  into a hidden `pwdStore` input, but that input sits after the form's
  closing tag, so the browser never posts it. ecw does not send it either.
- **"Hex" is not hex.** The key exchange's values are used as raw
  characters. Parsing them as hex gives an 8-byte key and a sign-in that
  is refused like a wrong password.
- **A password beyond ASCII.** The script pads by the string's length in
  UTF-16 units and encrypts its UTF-8 bytes, so a non-ASCII password does
  not fill whole blocks. ecw refuses it rather than send it wrong.
- **A refused sign-in is a redirect, not a 401.** The status is 302 either
  way; only `Location` tells.
- **Every failed sign-in counts toward the lock.** ecw signs in again at
  most once per command, and no command does after a refusal.

## The patient API (healow)

eClinicalWorks' certified patient API is FHIR R4 (US Core 6.1.0) at
`https://fhir4.healow.com/fhir/r4/<practice code>`, with SMART sign-in at
`https://oauthserver.eclinicalworks.com/oauth/oauth2/`. A practice serves
it only when it has turned the module on.

- healow publishes the practices with it on:
  `https://connect4.healow.com/apps/api/v1/fhir/activated_clinical_endpoints`,
  an unauthenticated FHIR Bundle of `Endpoint` and `Organization` resources
  keyed by practice code (about 15 MB and 17,000 practices in November
  2026). `ecw orgs check` reads it.
- **Trap:** `<base>/.well-known/smart-configuration` and `<base>/metadata`
  answer 200 for any six-letter code, a made-up one included, so a 200 there
  does not show that a practice has the API on. Only the list does.
