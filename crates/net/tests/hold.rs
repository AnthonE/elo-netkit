//! A seat kept for a player whose line has gone, over real sockets: cut and dialled again inside
//! the hold they have the same seat and are who they were; a stranger with no token has nothing;
//! after the hold the seat is free; someone who says they are leaving is not kept; and a player
//! who is only silent is never put away at all.

use std::time::{Duration, Instant};

use netkit_net::bot::Bot;
use netkit_net::{Config, Server, serve};
use netkit_room::toy::{Pick, Toy};

const HOLD: Duration = Duration::from_secs(2);

async fn server(hold: Option<Duration>) -> Server {
    let config =
        Config { http: "127.0.0.1:0".parse().unwrap(), udp: 0, bots: false, hold, ..Config::default() };
    serve::<Toy>(config).await.unwrap()
}

async fn join(s: &Server, room: &str) -> Bot<Toy> {
    Bot::<Toy>::join("127.0.0.1", s.udp, s.cert.as_deref(), room).await.unwrap()
}

async fn back(s: &Server, room: &str, seat: usize, token: &str) -> anyhow::Result<Bot<Toy>> {
    Bot::<Toy>::back("127.0.0.1", s.udp, s.cert.as_deref(), room, seat, token).await
}

/// Plays for `ms`, holding nothing.
async fn play(bot: &mut Bot<Toy>, ms: u64) {
    bot.play(Duration::from_millis(ms), |_| Default::default()).await.unwrap();
}

/// Waits until `done` (or for `most`), and says whether it was.
async fn until(most: Duration, done: impl Fn() -> bool) -> bool {
    let end = Instant::now() + most;
    while !done() && Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    done()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_line_cut_and_dialled_again_inside_the_hold_has_the_same_seat_and_state() {
    let s = server(Some(HOLD)).await;
    let n = |name: &str| s.counts().get(name).expect(name);
    // Two in a room, so the one who goes is not in the first seat free.
    let mut other = join(&s, "ours").await;
    let mut player = join(&s, "ours").await;
    let (seat, token) = (player.seat, player.token.clone().expect("no token was given"));
    assert_eq!((player.hold, token.len()), (HOLD.as_secs_f64(), 32));
    assert_ne!(other.token, player.token);
    // They do something that is theirs in the game, and which a leave would give up.
    play(&mut player, 300).await;
    assert!(player.client.act(Pick { what: 7 }));
    play(&mut player, 400).await;
    let before = player.client.me_now().unwrap();
    assert_eq!(before.picked, 7);

    // The line is cut. The seat is not given up: they are still one of the two playing.
    player.cut().await;
    assert!(until(Duration::from_secs(1), || n("seats_kept") == 1).await, "the seat was not kept");
    play(&mut other, 300).await;
    assert_eq!((s.players(), n("left"), n("seats_swept")), (2, 0, 0));

    // A stranger asks for it: with a guess, and with another seat's token. Neither has it, and
    // neither costs its player the seat.
    let guess = "00112233445566778899aabbccddeeff";
    for wrong in [guess, other.token.as_deref().unwrap()] {
        let refused = back(&s, "ours", seat, wrong).await.err().expect("a stranger was given the seat");
        assert_eq!(refused.to_string(), "your seat was not kept: you were away too long");
    }
    assert!(back(&s, "elsewhere", seat, &token).await.is_err(), "a room that is not there");
    assert_eq!((n("back_refused"), n("join_seat_gone"), s.players()), (2, 3, 2));

    // Their own page dials again, inside the hold: the same seat, and who they were.
    let mut again = back(&s, "ours", seat, &token).await.expect("their own seat was refused them");
    assert_eq!((again.seat, again.room.as_str(), again.token.as_deref()), (seat, "ours", Some(&*token)));
    play(&mut again, 500).await;
    let after = again.client.me_now().expect("nothing reached them on the new line");
    assert_eq!((after.picked, after.x, after.y), (7, before.x, before.y), "they are not who they were");
    assert_eq!((n("seats_taken_back"), n("seats_given_up"), n("left"), n("seated")), (1, 0, 0, 2));
    // And it is theirs for good again: well past the hold they are playing still.
    let ticks = again.client.ticks().0;
    play(&mut again, HOLD.as_millis() as u64 + 500).await;
    assert!(again.client.ticks().0 > ticks + 50, "the seat taken back was given up all the same");
    assert!(again.client.act(Pick { what: 8 }));
    play(&mut again, 400).await;
    assert_eq!((again.client.me_now().unwrap().picked, s.players()), (8, 2));
}

#[tokio::test(flavor = "multi_thread")]
async fn after_the_hold_the_seat_is_free_and_whoever_says_they_leave_is_not_kept_at_all() {
    let s = server(Some(HOLD)).await;
    let n = |name: &str| s.counts().get(name).expect(name);
    let mut player = join(&s, "").await;
    let (room, seat, token) = (player.room.clone(), player.seat, player.token.clone().unwrap());
    play(&mut player, 300).await;
    assert!(player.client.act(Pick { what: 7 }));
    play(&mut player, 300).await;
    let cut = Instant::now();
    player.cut().await;
    assert!(until(Duration::from_secs(1), || n("seats_kept") == 1).await);
    // Kept for the hold, and then free: nobody is in the room, and it is counted as given up.
    tokio::time::sleep(HOLD / 2).await;
    assert_eq!(s.players(), 1, "given up {:?} into a hold of {HOLD:?}", cut.elapsed());
    assert!(until(HOLD, || s.players() == 0).await, "the seat was kept past its hold");
    assert!(cut.elapsed() >= HOLD, "given up {:?} into a hold of {HOLD:?}", cut.elapsed());
    assert_eq!((n("seats_given_up"), n("seats_taken_back"), n("left")), (1, 0, 0));
    // Too late, they are told so, in words; and the seat is the next player's, who starts anew.
    let late = back(&s, &room, seat, &token).await.err().expect("a seat given up was given back");
    assert_eq!(late.to_string(), "your seat was not kept: you were away too long");
    let mut next = join(&s, "").await;
    assert_eq!((next.seat, next.room.as_str()), (seat, room.as_str()));
    play(&mut next, 400).await;
    assert_eq!(next.client.me_now().unwrap().picked, 0, "the next player was given the last one's things");

    // Someone who leaves and says so: their seat is free at once, with no hold to wait out.
    next.leave().await;
    assert!(until(Duration::from_millis(500), || s.players() == 0).await, "a leave was kept like a loss");
    assert_eq!((n("left"), n("seats_kept")), (1, 1));
}

/// Someone back for their seat on a line that cannot be told it has it (nothing written to it
/// is taken, though it answers pings): the answer is given up on, as any is, but the seat is kept
/// again for the token they still hold. It is not given up as a newcomer's would be, who never
/// heard they had one.
#[tokio::test(flavor = "multi_thread")]
async fn a_seat_taken_back_on_a_line_that_takes_no_answer_is_kept_again_and_not_given_up() {
    use wtransport::tls::Sha256Digest;
    let s = server(Some(HOLD)).await;
    let n = |name: &str| s.counts().get(name).expect(name);
    let mut player = join(&s, "").await;
    let (room, seat, token) = (player.room.clone(), player.seat, player.token.clone().unwrap());
    play(&mut player, 200).await;
    player.cut().await;
    assert!(until(Duration::from_secs(1), || n("seats_kept") == 1).await);
    // They dial and say who they are, on a line whose stream takes sixteen bytes unread: less
    // than the answer. The room gives the seat back to them; they are never told.
    let cert = s.cert.clone().unwrap();
    let hash: Vec<u8> = (0..32).map(|k| u8::from_str_radix(&cert[2 * k..2 * k + 2], 16).unwrap()).collect();
    let mut config = wtransport::ClientConfig::builder()
        .with_bind_config(wtransport::config::IpBindConfig::InAddrAnyV4)
        .with_server_certificate_hashes([Sha256Digest::new(hash.try_into().unwrap())])
        .build();
    let mut transport = wtransport::quinn::TransportConfig::default();
    transport.stream_receive_window(16u32.into());
    transport.keep_alive_interval(Some(Duration::from_millis(500)));
    config.quic_config_mut().transport_config(std::sync::Arc::new(transport));
    let url = format!("https://127.0.0.1:{}/play", s.udp);
    let line = wtransport::Endpoint::client(config).unwrap().connect(url).await.unwrap();
    let (mut tx, rx) = line.open_bi().await.unwrap().await.unwrap();
    let rules = netkit_room::rules::<Toy>();
    let hello =
        format!("{{\"rules\":\"{rules:016x}\",\"room\":\"{room}\",\"seat\":{seat},\"token\":\"{token}\"}}\n");
    tx.write_all(hello.as_bytes()).await.unwrap();
    assert!(until(Duration::from_secs(2), || n("seats_taken_back") == 1).await, "the seat was not given");
    // The server gives up on the answer, and closes that line. The seat is not given up with
    // it: it is kept again, from then, and nobody left the game.
    let closed = tokio::time::timeout(Duration::from_secs(8), line.closed()).await;
    assert!(closed.is_ok(), "a line that never took its answer was kept");
    drop((tx, rx));
    assert!(until(Duration::from_secs(1), || n("seats_kept") == 2).await, "the seat was not kept again");
    assert_eq!((s.players(), n("left"), n("seats_swept"), n("seats_given_up")), (1, 0, 0, 0));
    assert_eq!(n("join_answer_unsent"), 1);
    // And it is theirs: on a line that works, inside the new hold, they have it.
    let mut again = back(&s, &room, seat, &token).await.expect("their seat was given up under them");
    play(&mut again, 300).await;
    assert_eq!((again.seat, s.players(), n("seats_taken_back")), (seat, 1, 2));
}

/// Someone whose line went comes back for their seat while the server only waits to stop: they
/// are one of those it waits for. They have the seat, and are told of the stop straight after,
/// in the same breath as the answer or not.
#[tokio::test(flavor = "multi_thread")]
async fn a_seat_is_taken_back_while_the_server_waits_to_stop_and_its_player_told_of_the_stop() {
    let s = server(Some(Duration::from_secs(20))).await;
    let n = |name: &str| s.counts().get(name).expect(name);
    // A few, so that the answer and the word after it come together for one at least.
    let mut gone = vec![];
    for _ in 0..4 {
        let mut player = join(&s, "").await;
        gone.push((player.room.clone(), player.seat, player.token.clone().unwrap()));
        play(&mut player, 200).await;
        player.cut().await;
    }
    assert!(until(Duration::from_secs(1), || n("seats_kept") == 4).await);
    s.drain(Duration::from_secs(10));
    for (room, seat, token) in &gone {
        let mut again = back(&s, room, *seat, token).await.expect("back during the grace was refused");
        assert_eq!(again.seat, *seat);
        play(&mut again, 300).await;
        assert_eq!((again.stopping, &again.bye), (Some(10), &None));
        assert!(again.client.me_now().is_some(), "nothing reached them");
        again.leave().await;
    }
    assert_eq!((n("seats_taken_back"), n("join_seat_gone")), (4, 0));
    // Nobody new is seated meanwhile, as ever.
    assert!(Bot::<Toy>::join("127.0.0.1", s.udp, s.cert.as_deref(), "").await.is_err());
}

/// One address that joins and cuts its line over and over, a connection at a time, does not fill
/// the server with seats kept for nobody: with its share kept it is seated nowhere new until one
/// is free. And the twin: whoever of theirs comes back for a seat has it all the same.
#[tokio::test(flavor = "multi_thread")]
async fn an_address_cannot_fill_the_server_with_kept_seats_and_its_players_still_come_back() {
    use netkit_net::admit::Limits;
    const KEPT: Duration = Duration::from_secs(5);
    // This machine counted as any address, with a share of three.
    let limits = Limits { loopback_excepted: false, per_address: 3, ..Limits::default() };
    let config = Config {
        http: "127.0.0.1:0".parse().unwrap(),
        udp: 0,
        bots: false,
        hold: Some(KEPT),
        rooms: 2,
        limits,
        ..Config::default()
    };
    let s = serve::<Toy>(config).await.unwrap();
    let n = |name: &str| s.counts().get(name).expect(name);
    let began = Instant::now();
    let mut gone = vec![];
    for _ in 0..3 {
        let player = join(&s, "").await;
        gone.push((player.room.clone(), player.seat, player.token.clone().unwrap()));
        player.cut().await;
    }
    assert!(until(Duration::from_secs(1), || n("seats_kept") == 3).await);
    // (An address opens only so many connections in a while: its next is let in after this.)
    tokio::time::sleep(Duration::from_millis(2_000)).await;
    // A fourth: the server has 29 seats free, and this address is not given one of them.
    let refused = Bot::<Toy>::join("127.0.0.1", s.udp, s.cert.as_deref(), "").await;
    let why = refused.err().expect("a fourth seat was given to an address with three kept").to_string();
    assert!(why.contains("their seats are being kept") && why.ends_with("try again in 5 seconds"), "{why}");
    assert_eq!((n("join_address_seats"), s.players(), n("seated")), (1, 3, 3));
    // One of theirs comes back for a seat, inside the hold: never refused.
    tokio::time::sleep(Duration::from_millis(1_800)).await;
    let (room, seat, token) = &gone[0];
    let mut again = back(&s, room, *seat, token).await.expect("their own seat was refused them");
    assert!(began.elapsed() < KEPT, "the test ran late: {:?}", began.elapsed());
    play(&mut again, 300).await;
    assert_eq!((again.seat, n("seats_taken_back")), (*seat, 1));
    // And once the others' holds are over, the address is seated again like any other.
    assert!(until(KEPT, || n("seats_given_up") == 2).await);
    tokio::time::sleep(Duration::from_millis(1_800)).await;
    let mut next = join(&s, "").await;
    play(&mut next, 200).await;
    assert_eq!((s.players(), n("join_address_seats")), (2, 1));
}

/// The twin: keeping seats puts nobody away. A player whose page says nothing for several holds
/// (a tab in the background) is on their line and in their seat throughout; only a line that
/// has gone starts a hold.
#[tokio::test(flavor = "multi_thread")]
async fn a_player_who_is_only_silent_keeps_their_seat_and_their_line() {
    let s = server(Some(Duration::from_secs(1))).await;
    let n = |name: &str| s.counts().get(name).expect(name);
    let mut player = join(&s, "").await;
    play(&mut player, 300).await;
    let before = player.client.ticks().0;
    // Not a word for four holds: no input, no ack.
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!((s.players(), n("seats_kept"), n("seats_given_up"), n("seats_swept")), (1, 0, 0, 0));
    // The match was sent to them all the while, on the same line, and they pick it up.
    play(&mut player, 300).await;
    assert!(player.client.ticks().0 > before + 100, "the match stopped for a quiet player");
    assert_eq!(n("sessions_seated"), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn where_seats_are_not_kept_a_line_that_goes_is_a_leave_as_it_was() {
    // The kit's own default (`Game::HOLD_SECS` is 0): no token, nothing kept.
    let s = server(None).await;
    let n = |name: &str| s.counts().get(name).expect(name);
    let mut player = join(&s, "").await;
    assert_eq!((player.token.as_deref(), player.hold), (None, 0.0));
    play(&mut player, 200).await;
    let (room, seat) = (player.room.clone(), player.seat);
    player.cut().await;
    assert!(until(Duration::from_secs(1), || s.players() == 0).await);
    assert_eq!((n("left"), n("seats_kept")), (1, 0));
    assert!(back(&s, &room, seat, "00112233445566778899aabbccddeeff").await.is_err());
}
