//! The page's half of connecting (`web/netkit.js`), run as the page's build is checked: in Node.

use std::path::Path;
use std::process::Command;

/// Runs one of the page's tests, and fails with what it said.
fn node(script: &str) {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../e2e").join(script);
    let ran = match Command::new("node").arg(&script).output() {
        Ok(ran) => ran,
        // (`cargo play check` needs Node too, and says so: this is not where to learn of it.)
        Err(e) => return eprintln!("not run: no Node here ({e})"),
    };
    let said = format!("{}{}", String::from_utf8_lossy(&ran.stdout), String::from_utf8_lossy(&ran.stderr));
    assert!(ran.status.success(), "{said}");
}

#[test]
fn the_page_gives_up_on_a_server_that_does_not_answer_and_never_on_one_that_does() {
    node("dial.mjs");
}

#[test]
fn the_page_says_why_a_match_ended_or_a_join_was_refused_and_takes_a_kept_seat_back() {
    node("line.mjs");
}
