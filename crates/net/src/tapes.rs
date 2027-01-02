//! Matches kept as files: each room's tape ([`Room::taped`]), written to a folder by a thread of
//! its own as the match is played, and there to be played again (`netkit_room::tape::replay`).
//!
//! A room's thread never touches a file, a lock or the heap for it. Once a second, or when a
//! block's worth has been written, it copies what its room has into a [`Block`] and hands that to
//! a queue made once for every room ([`QUEUE`] of them). If the queue is full the bytes stay in
//! the room, which has room for seconds more, and are offered again next tick; only a room whose
//! own tape fills is broken off, says so in its last byte, and is counted (`tapes_broken`). No
//! tick waits either way. The writer looks at the queue every [`LOOKS`] and is never woken: so
//! nothing a room's thread does for it is more than a copy.
//!
//! A file is `<seconds>-<number>.tape.part` while its match is played, and `.tape` once its room
//! has ended; what became of the match (ended, cut short, broken off) is said in the tape. A
//! room that ends with the queue full for [`LAST_WORD`] lets the last of its tape go: that is
//! counted (`tapes_failed`), and its file stays a part, cut short, and open until the server
//! stops. It
//! holds the match's seed and its salt: the folder is not one to serve, and on Unix the files are their
//! owner's alone to read.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, TrySendError, sync_channel};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use netkit_room::Room;
use netkit_sim::Game;

use crate::counts::{Counts, up};

/// Bytes of tape in a block: with what says whose it is, a kilobyte.
const BLOCK: usize = 1016;
/// Blocks that may wait for the writer: a quarter of a megabyte, made once.
const QUEUE: usize = 256;
/// How often the writer looks for blocks.
const LOOKS: Duration = Duration::from_millis(50);
/// How long a room that has ended offers the last of its tape to a full queue.
const LAST_WORD: Duration = Duration::from_secs(1);

/// Some of one room's tape, in order.
pub(crate) struct Block {
    room: u32,
    len: u16,
    /// The room has ended: its file is closed.
    pub(crate) last: bool,
    bytes: [u8; BLOCK],
}

/// The server's end: it numbers the rooms.
pub(crate) struct Tapes {
    to: SyncSender<Block>,
    rooms: AtomicU32,
    counts: Arc<Counts>,
}

impl Tapes {
    /// Starts the writer, which writes into `dir` until every room and the server have gone.
    pub fn start(dir: &Path, counts: Arc<Counts>) -> std::io::Result<(Self, JoinHandle<()>)> {
        std::fs::create_dir_all(dir)?;
        let (to, from) = sync_channel(QUEUE);
        let dir = dir.to_path_buf();
        let theirs = counts.clone();
        let writer =
            thread::Builder::new().name("tapes".into()).spawn(move || write(&dir, &from, &theirs))?;
        Ok((Self { to, rooms: AtomicU32::new(0), counts }, writer))
    }

    /// A new room's end of the queue.
    pub fn reel(&self) -> Reel {
        let room = self.rooms.fetch_add(1, Ordering::Relaxed);
        Reel { to: self.to.clone(), room, counts: self.counts.clone() }
    }
}

/// A room's end: where its thread hands over what its room has written.
pub(crate) struct Reel {
    to: SyncSender<Block>,
    room: u32,
    /// The server's counts: what becomes of a tape as its room ends is counted there, since no
    /// tick of the room's follows to tell it.
    counts: Arc<Counts>,
}

impl Reel {
    /// A reel and the other end of its queue, which holds `queue` blocks.
    #[cfg(test)]
    pub fn alone(queue: usize, counts: Arc<Counts>) -> (Self, Receiver<Block>) {
        let (to, from) = sync_channel(queue);
        (Self { to, room: 0, counts }, from)
    }

    /// The first block of what `room` holds, offered to the queue: false if it had no room.
    fn offer<G: Game>(&self, room: &mut Room<G>, last: bool) -> bool {
        let tape = room.tape();
        let len = tape.len().min(BLOCK);
        let mut block =
            Block { room: self.room, len: len as u16, last: last && len == tape.len(), bytes: [0; BLOCK] };
        block.bytes[..len].copy_from_slice(&tape[..len]);
        // (A writer that has gone is a queue that stays full.)
        let took =
            !matches!(self.to.try_send(block), Err(TrySendError::Full(_) | TrySendError::Disconnected(_)));
        if took {
            room.took(len);
        }
        took
    }

    /// After a step: whole blocks are handed over, and once a second whatever there is.
    pub fn turn<G: Game>(&self, room: &mut Room<G>) {
        let all = room.tick().is_multiple_of(G::TICK_HZ.max(1));
        while room.tape().len() >= BLOCK || (all && !room.tape().is_empty()) {
            if !self.offer(room, false) {
                return;
            }
        }
    }

    /// The room has ended: the tape says so, unless its game `panicked` (that one is cut short
    /// where it was), and the last of it is handed over. Nobody's tick waits on a room that is
    /// over, so a full queue is waited on here, for a moment: after that the rest is let go,
    /// and counted.
    pub fn close<G: Game>(&self, room: &mut Room<G>, panicked: bool) {
        if !panicked {
            let was = room.stats().tape_broken;
            room.end();
            // A tape with no room left for its end is broken off there, as at any step.
            if room.stats().tape_broken > was {
                up(&self.counts.rooms.tapes_broken);
            }
        }
        let mut tries = LAST_WORD.as_millis() / 5;
        loop {
            if self.offer(room, true) {
                if room.tape().is_empty() {
                    return;
                }
            } else if tries == 0 {
                up(&self.counts.server.tapes_failed);
                tracing::warn!("a match's tape is not kept to its end: nothing took it in {LAST_WORD:?}");
                return;
            } else {
                tries -= 1;
                thread::sleep(Duration::from_millis(5));
            }
        }
    }
}

#[cfg(test)]
impl Block {
    pub fn bytes(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len)]
    }
}

/// A new file nobody else has: its owner's alone to read, since a match's seed and salt are in it.
fn create(at: &Path) -> std::io::Result<File> {
    let mut new = File::options();
    new.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut new, 0o600);
    new.open(at)
}

/// The writer's thread: each block to its room's file, until every sender has gone.
fn write(dir: &Path, from: &Receiver<Block>, counts: &Counts) {
    // A room's file and where it is, or nothing once it failed: the rest of that tape is let go.
    let mut open: BTreeMap<u32, Option<(File, PathBuf)>> = BTreeMap::new();
    loop {
        let block = match from.try_recv() {
            Ok(block) => block,
            Err(TryRecvError::Empty) => {
                thread::sleep(LOOKS);
                continue;
            }
            Err(TryRecvError::Disconnected) => return,
        };
        let file = open.entry(block.room).or_insert_with(|| {
            let secs = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
            let at = dir.join(format!("{secs}-{}.tape.part", block.room));
            create(&at).inspect_err(|e| failed(counts, &at, e)).ok().map(|f| (f, at))
        });
        if let Some((f, at)) = file
            && let Err(e) = f.write_all(&block.bytes[..usize::from(block.len)])
        {
            failed(counts, at, &e);
            *file = None;
        }
        if block.last
            && let Some(Some((f, at))) = open.remove(&block.room)
        {
            drop(f);
            match std::fs::rename(&at, at.with_extension("")) {
                Ok(()) => up(&counts.server.tapes_kept),
                Err(e) => failed(counts, &at, &e),
            }
        }
    }
}

fn failed(counts: &Counts, at: &Path, e: &std::io::Error) {
    up(&counts.server.tapes_failed);
    tracing::warn!("a match's tape is not kept: {}: {e}", at.display());
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use netkit_room::tape::{End, replay};
    use netkit_room::toy::Toy;

    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("netkit-tapes-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn until(done: impl Fn() -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(5);
        while !done() && Instant::now() < end {
            thread::sleep(Duration::from_millis(5));
        }
        done()
    }

    #[test]
    fn a_match_is_a_part_while_it_is_played_and_a_tape_its_owners_alone_once_it_ends() {
        let (dir, counts) = (folder("kept"), Arc::<Counts>::default());
        let (tapes, writer) = Tapes::start(&dir, counts.clone()).unwrap();
        let mut rooms = [Room::<Toy>::taped(7, true), Room::<Toy>::taped(8, true)];
        let reels = [tapes.reel(), tapes.reel()];
        let names = |ending: &str| -> Vec<PathBuf> {
            let all = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path());
            all.filter(|p| p.to_string_lossy().ends_with(ending)).collect()
        };
        for _ in 0..600 {
            for (room, reel) in rooms.iter_mut().zip(&reels) {
                room.step();
                reel.turn(room);
            }
        }
        assert!(until(|| names(".tape.part").len() == 2), "{:?}", names(""));
        // One ends, and one's game panics: its tape stops where it was.
        reels[0].close(&mut rooms[0], false);
        reels[1].close(&mut rooms[1], true);
        assert!(until(|| counts.server.tapes_kept.load(Ordering::Relaxed) == 2));
        let kept = names(".tape");
        assert_eq!((kept.len(), names(".part").len()), (2, 0));
        let mut ends = vec![];
        for at in &kept {
            #[cfg(unix)]
            {
                let mode =
                    std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(at).unwrap().permissions());
                assert_eq!(mode & 0o777, 0o600, "{}", at.display());
            }
            let played = replay::<Toy>(&std::fs::read(at).unwrap()).unwrap();
            assert_eq!(played.ticks, 600);
            ends.push(played.end);
        }
        ends.sort_by_key(|e| *e == End::CutShort);
        assert_eq!(ends, [End::Finished, End::CutShort]);
        // With every room and the server gone, the writer is done.
        drop((tapes, reels));
        assert!(until(|| writer.is_finished()));
        assert_eq!(counts.server.tapes_failed.load(Ordering::Relaxed), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_tape_with_nowhere_to_go_is_counted_and_holds_nobody_up() {
        let (dir, counts) = (folder("nowhere"), Arc::<Counts>::default());
        let (tapes, _writer) = Tapes::start(&dir, counts.clone()).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        let (mut room, reel) = (Room::<Toy>::taped(7, true), tapes.reel());
        for _ in 0..3_000 {
            room.step();
            reel.turn(&mut room);
            // (As a room's thread: a tick apart, so the writer looks between.)
            thread::sleep(Duration::from_micros(100));
        }
        reel.close(&mut room, false);
        assert!(until(|| counts.server.tapes_failed.load(Ordering::Relaxed) == 1));
        // Its blocks were taken and let go: the room's own tape never filled.
        assert_eq!((room.stats().tape_broken, counts.server.tapes_kept.load(Ordering::Relaxed)), (0, 0));
    }
}
