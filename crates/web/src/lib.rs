//! A game as one WebAssembly file with a plain interface: numbers in, numbers out, bytes and floats
//! in shared memory. No `wasm-bindgen`, so there is no tool to install and no version to match:
//! `cargo build --target wasm32-unknown-unknown` is the whole build. `web/netkit.js` is the other
//! side of it.
//!
//! The same file is the player's half ([`Client`]) and, when a page asks, the whole match
//! ([`Room`]).

#![forbid(unsafe_code)]

use std::fmt::Write;

use netkit_client::Client;
use netkit_room::{Room, rules};
use netkit_sim::{Game, Record, floats};

/// Bytes and floats the page and the game hand each other.
const BYTES: usize = 64 * 1024;

pub struct Door<G: Game> {
    client: Client<G>,
    room: Option<Room<G>>,
    /// What the room sent this step: a seat, and where in `post` its bytes are.
    mail: Vec<(usize, usize, usize)>,
    post: Vec<u8>,
    bytes: Vec<u8>,
    floats: Vec<f32>,
}

impl<G: Game> Default for Door<G> {
    fn default() -> Self {
        let a_thing = 1 + <G::Entity as Record>::LEN;
        Self {
            client: Client::new(),
            room: None,
            mail: Vec::new(),
            post: Vec::new(),
            bytes: vec![0; BYTES],
            floats: vec![0.0; 64 + G::MAX_ENTITIES * a_thing],
        }
    }
}

impl<G: Game> Door<G> {
    pub fn bytes(&self) -> *const u8 {
        self.bytes.as_ptr()
    }

    pub fn floats(&self) -> *const f32 {
        self.floats.as_ptr()
    }

    /// What the game is, as JSON in the bytes.
    pub fn schema(&mut self) -> usize {
        fn names<R: Record>(out: &mut String, what: &str) {
            let _ = write!(out, ",\"{what}\":[");
            for (k, n) in R::NAMES.iter().enumerate() {
                let _ = write!(out, "{}\"{n}\"", if k > 0 { "," } else { "" });
            }
            out.push(']');
        }
        let mut s = String::new();
        let _ = write!(s, "{{\"name\":\"{}\",\"hz\":{},\"seats\":{}", G::NAME, G::TICK_HZ, G::SEATS);
        s.push_str(",\"facts\":{");
        for (k, (name, v)) in G::PAGE.iter().enumerate() {
            let _ = write!(s, "{}\"{name}\":{v}", if k > 0 { "," } else { "" });
        }
        s.push('}');
        names::<G::Input>(&mut s, "input");
        names::<G::Act>(&mut s, "act");
        names::<G::Me>(&mut s, "me");
        names::<G::Entity>(&mut s, "entity");
        names::<G::Event>(&mut s, "event");
        s.push('}');
        self.bytes[..s.len()].copy_from_slice(s.as_bytes());
        s.len()
    }

    // ── the player ──

    pub fn receive(&mut self, len: usize, now: f64) -> bool {
        self.client.receive(&self.bytes[..len.min(BYTES)], now).is_ok()
    }

    /// What the player holds is in the floats. True when there is a packet to send.
    pub fn update(&mut self, now: f64) -> bool {
        self.client.update(now, G::Input::from_floats(&self.floats))
    }

    pub fn act(&mut self) -> bool {
        self.client.act(G::Act::from_floats(&self.floats))
    }

    /// The same seat is being taken back on a new line: the acts still held are kept for it.
    pub fn resume(&mut self) {
        self.client.resume();
    }

    pub fn packet(&mut self, now: f64) -> usize {
        self.client.packet(now, &mut self.bytes).unwrap_or(0)
    }

    /// An ack alone into the bytes, when a datagram was taken and the page's frames have stopped
    /// ([`Client::ack`]): its length, or 0 for none.
    pub fn ack(&mut self, now: f64) -> usize {
        self.client.ack(now, &mut self.bytes).unwrap_or(0)
    }

    /// What to draw, into the floats: whether there is a player yet, the player, how many things,
    /// then each one's number and fields. Returns how many things.
    pub fn frame(&mut self, now: f64) -> usize {
        let me = self.client.me(now);
        self.floats[0] = f32::from(u8::from(me.is_some()));
        let mut at = 1 + self.put(1, &me.unwrap_or_default());
        let count = at;
        at += 1;
        let mut n = 0;
        for (id, e) in self.client.things(now) {
            let f = floats(&e);
            self.floats[at] = id as f32;
            self.floats[at + 1..][..<G::Entity as Record>::LEN]
                .copy_from_slice(&f[..<G::Entity as Record>::LEN]);
            at += 1 + <G::Entity as Record>::LEN;
            n += 1;
        }
        self.floats[count] = n as f32;
        n
    }

    fn put<R: Record>(&mut self, at: usize, r: &R) -> usize {
        self.floats[at..][..R::LEN].copy_from_slice(&floats(r)[..R::LEN]);
        R::LEN
    }

    /// The next thing that happened, into the floats.
    pub fn event(&mut self, now: f64) -> bool {
        let e = self.client.event(now);
        if let Some(e) = &e {
            self.put(0, e);
        }
        e.is_some()
    }

    /// Round trip (ms), ticks ahead, ticks behind, ticks missed of 30, the last correction, the
    /// newest snapshot's tick, the newest input's, the events the server never sent and the
    /// times it said so, how long since the server's last word on the player (ms), whether
    /// that is too old to predict on from, and the datagrams not taken: late, against a record
    /// not kept, and not a server's.
    pub fn health(&mut self) {
        let (h, (snapshot, input)) = (self.client.health(), self.client.ticks());
        self.floats[..14].copy_from_slice(&[
            h.rtt_ms,
            h.lead,
            h.behind,
            f32::from(h.missed),
            h.correction,
            snapshot as f32,
            input as f32,
            h.events_missed as f32,
            h.event_gaps as f32,
            h.silent_ms,
            f32::from(u8::from(h.stale)),
            h.late as f32,
            h.no_baseline as f32,
            h.refused as f32,
        ]);
    }

    // ── the match ──

    pub fn room_new(&mut self, seed: u32, bots: bool) {
        self.room = Some(Room::new(u64::from(seed), bots));
    }

    pub fn room_join(&mut self) -> i32 {
        self.room.as_mut().and_then(Room::join).map_or(-1, |s| s as i32)
    }

    pub fn room_leave(&mut self, seat: usize) {
        if let Some(r) = self.room.as_mut().filter(|_| seat < G::SEATS) {
            r.leave(seat);
        }
    }

    pub fn room_receive(&mut self, seat: usize, len: usize, now: f64) -> bool {
        let bytes = &self.bytes[..len.min(BYTES)];
        let room = self.room.as_mut().filter(|_| seat < G::SEATS);
        room.is_some_and(|r| r.receive(seat, bytes, micros(now)).is_ok())
    }

    /// One step; returns how many datagrams there are to deliver.
    pub fn room_step(&mut self, now: f64) -> usize {
        self.mail.clear();
        self.post.clear();
        if let Some(r) = &mut self.room {
            r.step();
            r.send(micros(now), &mut |seat, b| {
                self.mail.push((seat, self.post.len(), b.len()));
                self.post.extend_from_slice(b);
            });
        }
        self.mail.len()
    }

    /// Datagram `k` of the step into the bytes: its length, and its seat above that (16 bits each).
    pub fn room_mail(&mut self, k: usize) -> u32 {
        let Some(&(seat, at, len)) = self.mail.get(k) else { return 0 };
        self.bytes[..len].copy_from_slice(&self.post[at..][..len]);
        (seat as u32) << 16 | len as u32
    }

    /// What a page and a server compare ([`rules`]).
    pub fn rules(&self) -> u64 {
        rules::<G>()
    }

    /// A match of bots, as a number, for `cargo play check`.
    pub fn played(&self, ticks: u32) -> u64 {
        netkit_room::played::<G>(ticks)
    }
}

fn micros(now: f64) -> u64 {
    (now.max(0.0) * 1e6) as u64
}

/// Puts a game in its WebAssembly file: `netkit_web::export!(MyGame);` once, in a `cdylib`.
#[macro_export]
macro_rules! export {
    ($game:ty) => {
        #[cfg(target_arch = "wasm32")]
        #[allow(unsafe_code)] // `no_mangle` counts as unsafe; nothing else here is.
        mod __netkit_door {
            use super::*;
            type Door = $crate::Door<$game>;
            std::thread_local! {
                static DOOR: std::cell::RefCell<Door> = std::cell::RefCell::new(Door::default());
            }
            fn with<R>(f: impl FnOnce(&mut Door) -> R) -> R {
                DOOR.with(|d| f(&mut d.borrow_mut()))
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn nk_bytes() -> *const u8 {
                with(|d| d.bytes())
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn nk_floats() -> *const f32 {
                with(|d| d.floats())
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn nk_schema() -> u32 {
                with(|d| d.schema() as u32)
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn nk_receive(len: u32, now: f64) -> i32 {
                with(|d| d.receive(len as usize, now) as i32)
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn nk_update(now: f64) -> i32 {
                with(|d| d.update(now) as i32)
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn nk_act() -> i32 {
                with(|d| d.act() as i32)
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn nk_resume() {
                with(|d| d.resume())
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn nk_packet(now: f64) -> u32 {
                with(|d| d.packet(now) as u32)
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn nk_ack(now: f64) -> u32 {
                with(|d| d.ack(now) as u32)
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn nk_frame(now: f64) -> u32 {
                with(|d| d.frame(now) as u32)
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn nk_event(now: f64) -> i32 {
                with(|d| d.event(now) as i32)
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn nk_health() {
                with(|d| d.health())
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn nk_room_new(seed: u32, bots: i32) {
                with(|d| d.room_new(seed, bots != 0))
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn nk_room_join() -> i32 {
                with(|d| d.room_join())
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn nk_room_leave(seat: u32) {
                with(|d| d.room_leave(seat as usize))
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn nk_room_receive(seat: u32, len: u32, now: f64) -> i32 {
                with(|d| d.room_receive(seat as usize, len as usize, now) as i32)
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn nk_room_step(now: f64) -> u32 {
                with(|d| d.room_step(now) as u32)
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn nk_room_mail(k: u32) -> u32 {
                with(|d| d.room_mail(k as usize))
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn nk_rules() -> u64 {
                with(|d| d.rules())
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn nk_played(ticks: u32) -> u64 {
                with(|d| d.played(ticks))
            }
        }
    };
}
