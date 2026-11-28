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
| `…/jsp/jspnew/template.jsp?templateUrl=loginfailed` | User name or password refused (seen live) | exit 3, `credential_refused` |
| `…/template.jsp?templateUrl=locked` | Locked after failed sign-ins (from the script) | exit 3 |
| the sign-in page | Not signed in | exit 5 |
| anywhere else | Signed in: ecw follows it on the portal and requires that the page it lands on is not the sign-in form | stored |

What a signed-in session's first page is, and what ends a session, are
checked with a real account; this section gains them then.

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
  most once per command, and never after a refusal.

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
