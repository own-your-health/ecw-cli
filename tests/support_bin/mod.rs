//! The binary the black-box tests run: this build's, or with `ECW_TEST_BIN`
//! an installed one (`make dogfood`), so a release is checked through the
//! same commands and error paths.

use assert_cmd::Command;

pub fn command() -> Command {
    match std::env::var_os("ECW_TEST_BIN").filter(|v| !v.is_empty()) {
        Some(bin) => Command::new(bin),
        None => Command::cargo_bin("ecw").unwrap(),
    }
}
