# The healow patient API: what registering takes

`ecw` reads the practice's portal and needs no registration. This page is
for the planned route through eClinicalWorks' patient API, which a practice
serves only when it has turned it on: `ecw orgs check <practice>` says
whether yours has. Nothing here is built into `ecw` yet, and nothing here
was registered to write it: it comes from healow's public developer pages
(November 2026), and the parts behind healow's sign-in are marked unknown.

## Which program

eClinicalWorks runs two:

- the **healow Developer Portal**
  (`https://connect4.healow.com/apps/jsp/dev/signIn.jsp`): patient-facing
  apps, where the patient signs in with their healow or portal account. This
  is the one for `ecw`.
- eClinicalWorks Connect (`https://fhir.eclinicalworks.com/ecwopendev/`):
  provider-facing and bulk apps, which each practice must activate.

There is no fee: eClinicalWorks says its certified APIs are free to
third-party developers "at this time", with 30 days' notice of any fee.

## Signing up

`https://connect4.healow.com/apps/jsp/dev/signUp.jsp`. Required fields:

| Section | Fields |
|---|---|
| Contact | First name, last name, job title, phone number (US), email (it becomes the user name) |
| Company | Company name, address, city, state, zip, website URL |
| Additional | Industry, and why you want "a strategic alliance with healow" |
| Security | Three security questions, and the terms checkbox |

The form is shaped for a company: it asks for a company name, a US phone
number and a website, and a company name can be registered only once (more
people join as co-developers). Nothing on the page bars an individual.

An email link then sets the password, and an eClinicalWorks support
account is made with it.

## Registering the app

After signing in, the patient-app registration has four steps: app
information (also its App Gallery listing), scopes, authorization settings,
and information shown on the patient's consent screen. The authorization
settings' exact fields are behind healow's sign-in: **unknown here**.

What is public:

| Setting | Value |
|---|---|
| Launch | SMART standalone, patient |
| Client types | public; confidential with a secret (`client_secret_basic` or `_post`); confidential with a key (`private_key_jwt`) |
| PKCE | S256 |
| Scopes | `openid fhirUser launch/patient offline_access`, and `patient/*.read` or per-resource `.read` / `.rs` |
| Redirect URI | registered in advance and matched exactly. Whether `http://127.0.0.1` loopback is accepted: **unknown** |
| Refresh token | 90 days, and only for a **confidential** app that asks for `offline_access`: "Public apps are not assigned with refresh token value" |
| Rate limit | 500 calls a minute per practice; over it, HTTP 429 for the rest of the minute |

So an app that exports without the patient each time is a confidential
one, and its secret is kept in the OS keychain like the vault's key.

## Review

healow's terms give it ten business days to verify the developer and five
more to enable the app for production: up to about three weeks. Once
registered, a standalone patient app is "live for all healow-powered
practices that have Patient APIs enabled"; no practice approves it.

## The terms' key points

From the developer terms on healow's Getting Started page:

- no request volume beyond reasonable use;
- no caching or storing of data except as the patient it is about
  authorizes;
- no reselling or service-bureau use;
- the app available in the US only, and data stored in the US only;
- encryption in transit and at rest, protected tokens, a log of who used
  or disclosed data, and a breach reported to healow within 24 hours;
- patients agree to healow's disclaimer that healow did not review the app.

## Storing the result

Not built yet. When it is, `ecw config set client_id <ID>` stores the
client id in the config and `ecw auth set-credential --stdin` the secret in
the keychain, and `ecw registration` prints what to enter in healow's form.
