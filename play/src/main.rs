//! `cargo play`: the one command. It builds the page, starts the server and says where to look.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, bail, ensure};
use game::Mine;
use netkit_net::bot::Bot;
use netkit_net::{Config, run};
use netkit_room::tape::{End, Played, Refused, VERSION, replay};
use netkit_sim::{Game, Pcg32, anything};

const HELP: &str = "\
cargo play [options]          build the page, start the server, play at http://127.0.0.1:8080
cargo play check              format, lint, tests, and that the browser plays the same game
cargo play pack [target]      a folder in dist/ to upload or hand someone: the page, and the
                              server beside it. target: another machine's, such as
                              x86_64-pc-windows-gnu
cargo play swarm N [url]      N players with no page, for ten seconds, and how the server did
cargo play verify DIR         every match written down in DIR (--tapes) played again on this
                              build: the second in which one first differs, if any does

options
  --http ADDR:PORT   where the page is served (127.0.0.1:8080)
  --udp PORT         the port players connect to (4433): open it in the firewall
  --host NAME        the address pages connect to, if not the page's own
  --cert F --key F   a certificate and its key (PEM); without them the server makes its own
  --rooms N          the most rooms at once (16)
  --per-address N    the most players from one address (8; this machine is let off)
  --rooms-per-address N   the most rooms opened from one address (2, and never over half)
  --grace SECS       asked to stop (Ctrl-C, SIGTERM) with players in: how long their matches go
                     on, told and with nobody new seated (5; 0 closes every line at once)
  --hold SECS        how long a seat is kept for a player whose line has gone, if not the
                     game's own HOLD_SECS (0: a lost line is a leave)
  --net-threads N    the threads the network is given, beside a thread a room (2)
  --tapes DIR        write every match down in DIR as it is played, to play again with
                     verify (each holds its match's seed and salt: not a folder to serve)
  --no-bots          leave empty seats empty
  --no-build         serve web/ as it is";

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("help" | "--help" | "-h") => {
            println!("{HELP}");
            Ok(())
        }
        Some("check") => check(),
        Some("pack") => pack(args.get(1).map(String::as_str)),
        Some("swarm") => {
            let n = args.get(1).and_then(|n| n.parse().ok()).context("how many? cargo play swarm 50")?;
            swarm(n, args.get(2).map_or("http://127.0.0.1:8080", String::as_str))
        }
        Some("verify") => verify(Path::new(args.get(1).context("which folder? cargo play verify DIR")?)),
        _ => play(&args),
    }
}

/// The kit's folder. (A packed server has none: it runs from beside its page.)
fn home() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/.."))
}

fn play(args: &[String]) -> anyhow::Result<()> {
    let beside = std::env::current_exe()?.parent().map(|d| d.join("page")).filter(|p| p.is_dir());
    let mut c =
        Config { page: Some(beside.clone().unwrap_or_else(|| home().join("web"))), ..Config::default() };
    c.keep = beside.is_none().then(|| home().join("target/keep"));
    let (mut build, mut tls) = (beside.is_none(), (None, None));
    let mut args = args.iter();
    while let Some(a) = args.next() {
        let mut value = || args.next().with_context(|| format!("{a} needs a value"));
        match a.as_str() {
            "--http" => c.http = value()?.parse().context("--http is like 127.0.0.1:8080")?,
            "--udp" => c.udp = value()?.parse().context("--udp is a port")?,
            "--host" => c.host = Some(value()?.clone()),
            "--cert" => tls.0 = Some(PathBuf::from(value()?)),
            "--key" => tls.1 = Some(PathBuf::from(value()?)),
            "--rooms" => c.rooms = value()?.parse().context("--rooms is a number")?,
            "--per-address" => {
                c.limits.per_address = value()?.parse().context("--per-address is a number")?
            }
            "--rooms-per-address" => {
                c.limits.rooms_per_address = value()?.parse().context("--rooms-per-address is a number")?
            }
            "--grace" => {
                let secs: f64 = value()?.parse().context("--grace is a number of seconds")?;
                ensure!(secs.is_finite() && (0.0..=86_400.0).contains(&secs), "--grace is 0 to 86400");
                c.grace = Duration::from_secs_f64(secs);
            }
            "--hold" => {
                let secs: f64 = value()?.parse().context("--hold is a number of seconds")?;
                ensure!(secs.is_finite() && (0.0..=3_600.0).contains(&secs), "--hold is 0 to 3600");
                c.hold = Some(Duration::from_secs_f64(secs));
            }
            "--net-threads" => {
                c.net_threads = value()?.parse().context("--net-threads is a number")?;
                ensure!((1..=256).contains(&c.net_threads), "--net-threads is 1 to 256");
            }
            "--tapes" => c.tapes = Some(PathBuf::from(value()?)),
            "--no-bots" => c.bots = false,
            "--no-build" => build = false,
            other => bail!("{other}? \n\n{HELP}"),
        }
    }
    c.tls = match tls {
        (Some(cert), Some(key)) => Some((cert, key)),
        (None, None) => None,
        _ => bail!("--cert and --key go together"),
    };
    if build {
        build_page()?;
    }
    let open = beside.is_some();
    run::<Mine>(c, |s| {
        let at = format!("http://{}/", s.http);
        println!("{} is up: {at}  (players connect on UDP {})", Mine::NAME, s.udp);
        println!("open it in two windows and press Play online. Ctrl-C stops it (twice: now).");
        if open {
            open_browser(&at);
        }
    })
}

/// A packed game opens its own page: whoever unzipped it only ran a program.
fn open_browser(at: &str) {
    let (program, args): (_, &[&str]) = match std::env::consts::OS {
        "windows" => ("cmd", &["/C", "start", ""]),
        "macos" => ("open", &[]),
        _ => ("xdg-open", &[]),
    };
    if Command::new(program).args(args).arg(at).spawn().is_err() {
        println!("open {at} in a browser");
    }
}

/// Builds the page's half of the game. Returns the file.
fn build_wasm() -> anyhow::Result<PathBuf> {
    let target = "wasm32-unknown-unknown";
    cargo(&["build", "--quiet", "-p", "game", "--lib", "--target", target, "--profile", "web"]).with_context(
        || format!("the page didn't build. If it says the target may not be installed: rustup target add {target}"),
    )?;
    Ok(home().join("target").join(target).join("web/game.wasm"))
}

fn build_page() -> anyhow::Result<()> {
    let to = home().join("web/pkg");
    std::fs::create_dir_all(&to)?;
    std::fs::copy(build_wasm()?, to.join("game.wasm"))?;
    Ok(())
}

fn cargo(args: &[&str]) -> anyhow::Result<()> {
    // Its own cargo, whatever `cargo play` was started with.
    step(Command::new(std::env::var_os("CARGO").unwrap_or("cargo".into())).args(args))
}

fn step(c: &mut Command) -> anyhow::Result<()> {
    let status =
        c.current_dir(home()).status().with_context(|| format!("{:?} didn't start", c.get_program()))?;
    ensure!(status.success(), "{:?} failed", c.get_args().collect::<Vec<_>>());
    Ok(())
}

/// Runs something and keeps what it says to itself, unless it fails.
fn quietly(c: &mut Command) -> anyhow::Result<String> {
    let out =
        c.current_dir(home()).output().with_context(|| format!("{:?} didn't start", c.get_program()))?;
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    if !out.status.success() {
        eprint!("{said}{}", String::from_utf8_lossy(&out.stderr));
        bail!("{:?} failed", c.get_args().collect::<Vec<_>>());
    }
    Ok(said)
}

/// Touches nothing a running `cargo play` serves.
fn check() -> anyhow::Result<()> {
    let cargo_bin = || Command::new(std::env::var_os("CARGO").unwrap_or("cargo".into()));
    println!("format");
    cargo(&["fmt", "--all", "--check"]).context("cargo fmt puts it right")?;
    println!("lint");
    cargo(&["clippy", "--quiet", "--workspace", "--all-targets", "--", "-D", "warnings"])?;
    let said = quietly(cargo_bin().args(["test", "--quiet", "--release", "--workspace"]))?;
    let passed: u32 = said
        .lines()
        .filter_map(|l| l.strip_prefix("test result: ok. ")?.split(' ').next()?.parse::<u32>().ok())
        .sum();
    println!("tests: {passed} passed");
    let wasm = build_wasm()?;
    let hash = ["run", "--quiet", "--release", "-p", "play", "--example", "hash", "3000"];
    let here = quietly(cargo_bin().args(hash))?;
    let there = quietly(Command::new("node").arg(home().join("web/hash.mjs")).arg(wasm).arg("3000"))
        .context("this one needs Node (nodejs.org): it runs the page's build")?;
    let (here, there) = (here.trim(), there.trim());
    ensure!(
        here == there,
        "a match of bots went one way here ({here}) and another in the browser ({there}). Something \
         in the game differs between machines: a clock, HashMap order, or f32::sin and its like \
         (use netkit_sim::math)"
    );
    println!("the browser plays the same game: {here}");
    println!("all good");
    Ok(())
}

/// Plays again every tape in `dir`, and says of each how far it is the same match.
fn verify(dir: &Path) -> anyhow::Result<()> {
    let tape =
        |p: &PathBuf| p.to_string_lossy().ends_with(".tape") || p.to_string_lossy().ends_with(".tape.part");
    let all = std::fs::read_dir(dir).with_context(|| format!("no folder {}", dir.display()))?;
    let mut tapes: Vec<PathBuf> = all.filter_map(|e| Some(e.ok()?.path())).filter(tape).collect();
    tapes.sort();
    ensure!(!tapes.is_empty(), "no tapes in {}: cargo play --tapes DIR writes them", dir.display());
    let (mut whole, mut part, mut wrong, mut unplayed) = (0, 0, 0, 0);
    for at in &tapes {
        let name = at.file_name().unwrap_or_default().to_string_lossy();
        // (One that ended since the folder was listed has another name now: the rest are
        // still played.)
        let bytes = match std::fs::read(at) {
            Ok(bytes) => bytes,
            Err(e) => {
                unplayed += 1;
                println!("{name}: not played: not read ({e})");
                continue;
            }
        };
        // (A game changed since may panic on what it was handed then: that is said, and the
        // rest are still played.)
        let said = match std::panic::catch_unwind(|| replay::<Mine>(&bytes)) {
            Ok(Ok(Played { ticks, checked, end })) => {
                *(if end == End::Finished { &mut whole } else { &mut part }) += 1;
                match end {
                    End::Finished => format!("{ticks} ticks, the same to its end"),
                    End::CutShort => {
                        format!(
                            "{ticks} ticks and cut short (or still played), the same as far as tick {checked}"
                        )
                    }
                    End::Broken => format!(
                        "{ticks} ticks and broken off (written faster than it was kept), the same as far as tick {checked}"
                    ),
                }
            }
            Ok(Err(Refused::Differs { tick, same })) => {
                wrong += 1;
                format!("DIFFERS by tick {tick}: it was the same at tick {same}")
            }
            Ok(Err(Refused::Malformed { tick })) => {
                wrong += 1;
                format!("DAMAGED after {tick} ticks: nothing of ours wrote what follows")
            }
            Err(_) => {
                wrong += 1;
                "the game PANICKED playing it again".to_string()
            }
            Ok(Err(why)) => {
                unplayed += 1;
                match why {
                    Refused::OtherBuild { game } => {
                        format!("not played: a match of {game} as another build of it plays")
                    }
                    Refused::Version(v) => {
                        format!("not played: a tape of version {v}, and this kit's is {VERSION}")
                    }
                    _ => "not played: not a tape".to_string(),
                }
            }
        };
        // What its room said of its salt as it opened, for whoever was told it there.
        let salt = netkit_room::tape::salt(&bytes).map(|s| netkit_net::commitment(&s));
        println!("{name}: {said}{}", salt.map_or(String::new(), |c| format!(" (salt_commit {c})")));
    }
    println!(
        "{} tapes: {whole} the same to the end, {part} the same as far as they go, {wrong} not, \
         {unplayed} not played",
        tapes.len()
    );
    ensure!(
        wrong == 0,
        "a match went another way played again. Something in the game is not a function of its \
         inputs (a clock, HashMap order, something kept outside the game), the game was changed \
         since it was played, or the file was"
    );
    Ok(())
}

fn pack(target: Option<&str>) -> anyhow::Result<()> {
    build_page()?;
    let mut build = vec!["build", "--quiet", "--release", "-p", "play"];
    let mut from = home().join("target");
    if let Some(t) = target {
        build.extend(["--target", t]);
        from = from.join(t);
    }
    cargo(&build)?;
    let windows = target.map_or(cfg!(windows), |t| t.contains("windows"));
    let suffix = if windows { ".exe" } else { "" };
    let dist = home().join("dist").join(Mine::NAME);
    if dist.exists() {
        std::fs::remove_dir_all(&dist)?;
    }
    copy(&home().join("web"), &dist.join("page"))?;
    std::fs::copy(
        from.join("release").join(format!("play{suffix}")),
        dist.join(format!("{}{suffix}", Mine::NAME)),
    )?;
    println!("{}: run {}{suffix} in it, or upload page/ to any web host", dist.display(), Mine::NAME);
    Ok(())
}

fn copy(from: &Path, to: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let to = to.join(e.file_name());
        if e.file_type()?.is_dir() {
            copy(&e.path(), &to)?
        } else {
            std::fs::copy(e.path(), to).map(|_| ())?
        }
    }
    Ok(())
}

fn swarm(n: usize, url: &str) -> anyhow::Result<()> {
    let site = json(url, "netkit.json")?;
    let from = url.trim_start_matches("http://").split([':', '/']).next().unwrap_or("127.0.0.1");
    let host = site["host"].as_str().unwrap_or(from).to_string();
    let port = site["port"].as_u64().context("netkit.json has no port")? as u16;
    let cert = site["cert"].as_str().map(str::to_string);
    let run = Duration::from_secs(10);
    let began = Instant::now();
    tokio::runtime::Builder::new_multi_thread().enable_all().build()?.block_on(async {
        let mut all = vec![];
        for _ in 0..n {
            let (host, cert) = (host.clone(), cert.clone());
            all.push(tokio::spawn(async move {
                let mut b = Bot::<Mine>::join(&host, port, cert.as_deref(), "").await?;
                // Something else to hold, twice a second.
                b.play(run, |b| anything(&mut Pcg32::new(u64::from(b.client.ticks().1 / 15), b.seat as u64)))
                    .await?;
                anyhow::Ok((b.client.ticks().0, b.client.health()))
            }));
        }
        let (mut ok, mut missed, mut rtt, mut why) = (0u32, 0u32, 0f32, None);
        for b in all {
            match b.await? {
                Ok((_, h)) => {
                    ok += 1;
                    missed += u32::from(h.missed);
                    rtt = rtt.max(h.rtt_ms);
                }
                Err(e) => why = Some(e),
            }
        }
        println!(
            "{ok} of {n} played for {:.0} s; the slowest round trip {rtt:.0} ms",
            began.elapsed().as_secs_f32()
        );
        println!("inputs that came late: {missed} of {}", ok * 30);
        if let Some(e) = why {
            println!("one that didn't: {e}");
        }
        anyhow::Ok(())
    })?;
    let status = json(url, "status.json")?;
    for r in status["rooms"].as_array().into_iter().flatten() {
        println!(
            "room {}: {} ticks, {} late, {} overran, the longest step {} µs{}",
            r["room"],
            r["ticks"],
            r["late"],
            r["overran"],
            r["longest_us"],
            if r["stalled"] == true { ", STALLED" } else { "" }
        );
    }
    // Everything the server has dropped, refused, put off or ended, by its cause.
    let counted: Vec<String> = status["counts"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, n)| n.as_u64() > Some(0))
        .map(|(name, n)| format!("{name} {n}"))
        .collect();
    println!("counted since the server started: {}", counted.join(", "));
    Ok(())
}

/// A small JSON file over plain HTTP, which is all a server on this machine or network needs.
fn json(url: &str, file: &str) -> anyhow::Result<serde_json::Value> {
    let at = url.strip_prefix("http://").context("the address is like http://127.0.0.1:8080")?;
    let host = at.split('/').next().unwrap_or(at);
    let addr = if host.contains(':') { host.to_string() } else { format!("{host}:80") };
    let mut s =
        TcpStream::connect(&addr).with_context(|| format!("no server at {addr}: cargo play starts one"))?;
    s.set_read_timeout(Some(Duration::from_secs(5)))?;
    write!(s, "GET /{file} HTTP/1.0\r\nHost: {host}\r\n\r\n")?;
    let mut text = String::new();
    s.read_to_string(&mut text)?;
    let (_, body) = text.split_once("\r\n\r\n").context("not an answer")?;
    Ok(serde_json::from_str(body)?)
}
