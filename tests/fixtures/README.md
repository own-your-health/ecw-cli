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
  page that is not the sign-in form, with the CSRF meta tag and practice
  name signed-in pages carry.
- `portal/ccda.xml`: a minimal C-CDA written for the tests: one invented
  patient ("Example Person", identifier `E-0001` under the example OID
  `2.999.1`), the date `11111111`, and one section saying "no known
  allergies". Not a scrubbed record: it has the elements ecw reads
  (`recordTarget/patientRole/id`, `effectiveTime`) and nothing else.
- `portal/documents.json` and `documents-2.json`: the documents grid's two
  pages with three invented documents, an "Example letter", an "Example
  image" and an "Example report".

The rules: field names, types and codes may follow the portal's contract;
the values, and which items there are and in what order, are invented
without looking at any household's records. `tests/no_personal_data.rs`
checks every tracked file for the shapes personal data takes.

`written-by-v0.1.0.json` is a config, vault and vault key that v0.1.0's own code
wrote, with dummy values: the mock's account and a made-up vault key.
