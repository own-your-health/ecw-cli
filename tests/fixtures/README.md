# Fixtures

Synthetic, every one. None is a capture of a real portal answer, and none is
shaped on a real person's records.

- `portal/login.html`: a sign-in page with the fields the portal's own page
  carries (the CSRF meta tag, the form's hidden `token` and `sessionvalue`,
  `loginUser`, the practice name and practice code). The field names are the
  portal's contract; every value is invented: the practice is "Example
  Clinic", its code `ABCDEF`, tokens are zeros.
- `portal/encreq.json`: the sign-in key exchange's answer, with an invented
  16-character key and IV.
- `portal/home.html`: a signed-in page. Invented outright: it stands for any
  page that is not the sign-in form.

The rules: field names, types and codes may follow the portal's contract;
the values, and which items there are and in what order, are invented
without looking at any household's records. `tests/no_personal_data.rs`
checks every tracked file for the shapes personal data takes.
