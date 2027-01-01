//! The page's half of connecting (`web/netkit.js`), run as the page's build is checked: in Node.

use std::path::Path;
use std::process::Command;

#[test]
fn the_page_gives_up_on_a_server_that_does_not_answer_and_never_on_one_that_does() {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../e2e/dial.mjs");
    let ran = match Command::new("node").arg(&script).output() {
        Ok(ran) => ran,
        // (`cargo play check` needs Node too, and says so: this is not where to learn of it.)
        Err(e) => return eprintln!("not run: no Node here ({e})"),
    };
    let said = format!("{}{}", String::from_utf8_lossy(&ran.stdout), String::from_utf8_lossy(&ran.stderr));
    assert!(ran.status.success(), "{said}");
}
