//! The network has the threads it is told ([`Config::net_threads`]), two unless told: a real
//! process, its threads counted by name as the operating system has them.
#![cfg(target_os = "linux")]

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

use netkit_net::{Config, run};
use netkit_room::toy::Toy;

const THREADS: &str = "NETKIT_TEST_NET_THREADS";

/// Not a test of its own: the server the test below starts, as this same program run again.
#[test]
fn the_server_whose_threads_are_counted() {
    let Ok(threads) = std::env::var(THREADS) else { return };
    let mut config = Config { http: "127.0.0.1:0".parse().unwrap(), udp: 0, ..Config::default() };
    if let Ok(n) = threads.parse() {
        config.net_threads = n;
    }
    run::<Toy>(config, |_| {
        let named = |task: &std::fs::DirEntry| {
            std::fs::read_to_string(task.path().join("comm")).is_ok_and(|name| name.trim() == "net")
        };
        let net = std::fs::read_dir("/proc/self/task").unwrap().flatten().filter(named).count();
        println!("\nnet {net}");
    })
    .unwrap();
}

/// The threads named `net` in a server told `threads` (or nothing).
fn counted(threads: &str) -> usize {
    let mut process = Command::new(std::env::current_exe().unwrap())
        .args(["the_server_whose_threads_are_counted", "--exact", "--nocapture"])
        .env(THREADS, threads)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut said = BufReader::new(process.stdout.take().unwrap()).lines().map(Result::unwrap);
    let net = said.find_map(|l| l.strip_prefix("net ")?.parse().ok());
    let kill = Command::new("kill").args(["-TERM", &process.id().to_string()]).status().unwrap();
    assert!(kill.success() && process.wait().unwrap().success());
    net.expect("it never came up")
}

#[test]
fn the_network_has_the_threads_it_is_told() {
    assert_eq!(counted("unsaid"), 2, "unless told");
    assert_eq!(counted("1"), 1);
    assert_eq!(counted("3"), 3);
}
