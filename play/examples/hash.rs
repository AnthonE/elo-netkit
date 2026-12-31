//! What `cargo play check` compares with the browser's answer: a match of bots, as a number. Built
//! afresh each time, so it is the same source the page is built from.

fn main() {
    let ticks = std::env::args().nth(1).and_then(|n| n.parse().ok()).unwrap_or(3_000);
    println!("{:016x}", netkit_room::played::<game::Mine>(ticks));
}
