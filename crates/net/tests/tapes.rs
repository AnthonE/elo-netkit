//! Matches written down by a real server as they are played over real sockets, and played again:
//! people who come, act, lose their lines and take their seats back, leave, and are given up,
//! among bots, in two rooms at once. Every file is its match again, to the same hash at every
//! second and at the end.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use netkit_net::bot::Bot;
use netkit_net::{Config, serve};
use netkit_room::tape::{End, replay};
use netkit_room::toy::{Pick, Toy, wander};
use netkit_sim::Game;

async fn play(bot: &mut Bot<Toy>, ms: u64) {
    let seat = bot.seat;
    bot.play(Duration::from_millis(ms), |b| wander(b.client.ticks().1, seat)).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_match_a_real_server_writes_down_plays_again_to_the_same_hash() {
    let dir: PathBuf = std::env::temp_dir().join(format!("netkit-tapes-{}-served", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let config = Config {
        http: "127.0.0.1:0".parse().unwrap(),
        udp: 0,
        bots: true,
        hold: Some(Duration::from_millis(600)),
        tapes: Some(dir.clone()),
        ..Config::default()
    };
    let server = serve::<Toy>(config).await.unwrap();
    let join = |room: &'static str| Bot::<Toy>::join("127.0.0.1", server.udp, server.cert.as_deref(), room);
    let n = |name: &str| server.counts().get(name).expect(name);

    let (mut a, mut b, mut c, mut d) = (
        join("ours").await.unwrap(),
        join("ours").await.unwrap(),
        join("ours").await.unwrap(),
        join("ours").await.unwrap(),
    );
    let mut e = join("theirs").await.unwrap();
    for (k, bot) in [&mut a, &mut b, &mut c, &mut d, &mut e].into_iter().enumerate() {
        play(bot, 200).await;
        assert!(bot.client.act(Pick { what: 100 + k as u32 }));
    }
    play(&mut a, 300).await;
    // One line goes and its player is back for the seat; another's is never seen again and the
    // seat is given up; one says they are leaving.
    let (seat, token) = (b.seat, b.token.clone().unwrap());
    b.cut().await;
    c.cut().await;
    d.leave().await;
    play(&mut a, 200).await;
    let mut b = Bot::<Toy>::back("127.0.0.1", server.udp, server.cert.as_deref(), "ours", seat, &token)
        .await
        .unwrap();
    play(&mut b, 200).await;
    assert!(b.client.act(Pick { what: 200 }));
    for _ in 0..8 {
        play(&mut a, 100).await;
        play(&mut b, 100).await;
        play(&mut e, 100).await;
    }
    assert_eq!((n("seats_taken_back"), n("seats_given_up"), n("left")), (1, 1, 1));
    assert_eq!((n("tapes_broken"), n("tapes_failed"), n("rooms_opened")), (0, 0, 2));
    let ticks = n("ticks");

    // The server goes, every room ends, and each match is a file.
    drop((a, b, e, server));
    let tapes = || -> Vec<PathBuf> { std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).collect() };
    let whole =
        |all: &[PathBuf]| all.len() == 2 && all.iter().all(|p| p.extension().is_some_and(|e| e == "tape"));
    let end = Instant::now() + Duration::from_secs(5);
    while !whole(&tapes()) && Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(whole(&tapes()), "{:?}", tapes());
    let mut played = 0;
    for at in tapes() {
        let bytes = std::fs::read(&at).unwrap();
        let again = replay::<Toy>(&bytes).unwrap_or_else(|e| panic!("{}: {e:?}", at.display()));
        assert_eq!((again.end, again.checked), (End::Finished, again.ticks), "{}", at.display());
        assert!(again.ticks > Toy::TICK_HZ, "{again:?}");
        println!("{} ticks in {} bytes: the same", again.ticks, bytes.len());
        played += u64::from(again.ticks);
    }
    assert!(played >= ticks, "{played} ticks on tape of the {ticks} counted before the end");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A tape holds its match's salt while the match is played, and the page's folder is served:
/// a server asked to keep its tapes there does not start, by whatever path it is named.
#[tokio::test]
async fn no_server_starts_with_its_tapes_where_its_page_is_served() {
    let page: PathBuf = std::env::temp_dir().join(format!("netkit-tapes-{}-page", std::process::id()));
    let _ = std::fs::remove_dir_all(&page);
    std::fs::create_dir_all(page.join("art")).unwrap();
    let with = |tapes: PathBuf| Config {
        http: "127.0.0.1:0".parse().unwrap(),
        udp: 0,
        page: Some(page.clone()),
        tapes: Some(tapes),
        ..Config::default()
    };
    for inside in [page.clone(), page.join("tapes"), page.join("art").join("..").join("kept")] {
        let Err(why) = serve::<Toy>(with(inside.clone())).await else { panic!("{inside:?} was served") };
        assert!(why.to_string().contains("inside the page's folder"), "{why}");
    }
    // Beside it is somewhere else.
    let beside = page.with_extension("beside");
    drop(serve::<Toy>(with(beside.clone())).await.unwrap());
    let _ = (std::fs::remove_dir_all(&page), std::fs::remove_dir_all(&beside));
}
