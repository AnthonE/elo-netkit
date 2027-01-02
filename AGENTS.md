# For an agent working in this repo

A person has asked you for a multiplayer game, and this is a working one to
start from. Read `game/src/lib.rs` first: it is the whole game, tests and all,
and uses every part of the kit once (movement, coins, something to buy, grass
that hides you, bots). Then `web/main.js`, which draws it.

## Run and check

```bash
cargo play          # build and serve: http://127.0.0.1:8080
cargo play check    # must pass before you say it's done
```

`cargo play` keeps running: start it in the background, and restart it after
changing Rust. For a change to `web/` alone, reload the page. `check` can run
beside it.

`cargo play --tapes DIR` writes every match down in DIR as it is played: its
seed and its salt, who sat and left, and each act and each step's inputs as
the game was handed them. `cargo play verify DIR` plays each again on this build and
compares `hash` at every second and at the end: it names the tick by which
one differs and the last at which it was the same (a second apart: no tick
between is told), and says which played to their end and which only as far
as they go. A tape of a build whose name, records, seats or tick rate
differ, or whose bots go another way in their first five seconds, is
refused, not played; any other build's is played, and named where it differs
if its match comes to what changed. A wrong bit in a file shows as damage or
as a match that differs, unless it changes nothing the game was handed. A
tape holds its match's seed and salt from its first byte: DIR is not a
folder to serve (with DIR inside the page's folder the server does not
start), and a tape is nobody's to see until its match is over.

To see what you made, open the page in a browser you can drive. `game.match`
in its console is the match: `game.match.me`, `game.match.things`,
`game.match.health()`. `node e2e/play.mjs URL` plays it in two real browsers
(it needs Playwright): what is true of any game is in that file, and what is
true of yours goes in `e2e/mine.mjs`.

## Where things go

**Records.** Whatever crosses the network is declared with `record!`:

| a field written | is | crosses as |
|---|---|---|
| `x: range(-50.0, 50.0, 14)` | `f32` | 14 bits between the two; more is clamped |
| `facing: angle(8)` | `f32`, radians | 8 bits, wrapping |
| `speed: float` | `f32` | itself, exactly. Not in `Input` or `Act`: there, a `range` |
| `hue: bits(5)` | `u32` | 5 bits; more is clamped |
| `score: int(12)` | `i32` | 12 bits with a sign; more is clamped |
| `alive: flag` | `bool` | 1 bit |

On the page they are numbers under the same names; a flag is 0 or 1. A width
a kind can't have (a `range` of 1 bit, `bits(33)`) does not compile, and the
error names the field.

| you want | it goes in |
|---|---|
| what a player holds: a stick, fire held down | `Input`: `match.frame({ x, y, fire })`, every frame |
| what they do once: buy, pick, ready | `Act`: `match.act({ what: 2 })`. Decide in `act` whether they may |
| their own health, money, cooldowns | `Me` |
| what everyone may know: the round's clock, who leads | also `Me`, the same for all. What didn't change costs almost nothing |
| players, coins, shots | `Entity`: one record for all of them, with a `kind`, and each kind its own run of numbers |
| something that happened: a goal, a hit | `Event`, told to all or to one seat |
| who may hear of it, and how much | `hears(seat, event)`: the event, one with less in it, or `None`. Asked for each player an event is for |
| what a player who missed events must still know | `retell(seat, events)`: the score, whose turn. Better: keep what lasts in `Me` or an `Entity` |
| a thing at the edge of sight not to come and go | `see.was(id)` in `view`: whether this seat was shown it last. Once it was, show it from a little further, and no further: what is kept for good is a leak. A thing that moves is sent for those ticks too (Tag: 3% more bytes), and whoever the page calls hidden must be past the band |
| a number the page needs too | `PAGE`, then `kit.facts.name` |
| a roll nobody should know ahead: where the next coin lies, what a chest holds | `salted(salt)`: keep the `Salt`, and roll with `salt.dice(tick, what, who)` |

`MAX_ENTITIES` counts everything `view` may put. Raise it when you add a kind.

**Bots** hold what `bot` says and do what `bot_act` says. Give them only what a
player in that seat could see.

**Tests** of a game: `netkit_room::seen(&game, seat)` is what a player sees,
`Room::new(seed, true)` a match of bots, and `Events::with_room_for(8)`
somewhere for events to go (its `lost()` counts any there was no room for).
`netkit_room::leaks::gate(&rule, 1..9, 1_800)` plays whole matches and fails on
anything a seat was sent that your `Rule` says it may not know: write the rule
from the game's state, not from `view`. Each tick it judges all a page holds,
so a thing shown too long fails as one shown too soon. It fails too if the
rule kept nothing from anyone. `leaks::blind(&a, &b, seat)` holds a bot to
its seat's view: two games that seat can't tell apart, and its bot must do
the same in both.
`Room::taped(seed, true)` is a room that writes its match down (`tape()`,
`took(n)`, `end()`), and `tape::replay::<Mine>(&bytes)` plays it again.
`Room::salted(seed, Salt::new([7; 16]), true, false)` is a room with a salt
of its own; any other has the one of all zeros.

## The rules that matter

1. **The game is a function of its inputs.** In `game/`, no clock (count
   ticks), no threads, no `HashMap` or `HashSet` (their order differs), no
   files or network, and `netkit_sim::math::sin`, never `f32::sin`. Dice come
   from the seed (a `Pcg32`, kept in the game if it rolls on) or from the
   room's salt (rule 4): a match is its seed, its salt and its inputs. Clippy
   names most of these, and `cargo play check` plays a match of bots here
   and in the browser's build, with a salt that is fixed, and compares them. It sees only what bots do and what `hash` covers, so put
   every new piece of state in `hash`: a match played again from its tape is
   held to the same number. What `stand_in` answers reaches `step` as it
   would cross, as a bot's input does.
2. **`step` moves a player by calling `predict`.** One piece of code, or the
   player is pulled about. `predict` sees only `Me` and the input, so whatever
   affects how someone moves (a boost, a stun) is a field of `Me`.
3. **What moves a player is a `float` field of `Me`**; those cross exactly.
   Everything in `Entity` is for looking at: give it as few bits as look right.
4. **`view` is the only way out.** Leave out what a player shouldn't know. Never
   send it and hide it on the page. Remember what else gives it away: a
   scoreboard made from who you can see will be missing whoever is hidden,
   and a coin that goes says someone took it (so here no coin lies where
   the grass hides). Here a catch in the grass still shows on whichever of
   the two is seen (`it`, the shield): left so, and said in `hears`.
   An event is a way out too: one that names or places a hidden player is
   kept from those who can't see them in `hears`, which without a rule of
   yours lets everyone it was told to hear all of it. `Me` goes to its own
   seat as `me` returns it.
   A roll is a way out as well. Whoever has watched enough rolls of a
   `Pcg32` (where coins appeared) can work out the rest, so what must stay
   unknown until it shows is rolled by the room's salt: sixteen bytes a
   server draws for each room and hands to `salted` before anyone sits.
   `salt.draw(tick, what, who)` shows nothing of the salt or of any other
   draw. It is the same whenever asked: ask once for each thing rolled, with
   a `what` of your own for each kind, and never with a number a player
   picks freely. `salt.dice(tick, what, who)` is that draw as a `Pcg32`, for
   a thing that takes several rolls: all of one `dice` must show together,
   since a few of its rolls give away the rest. What stays hidden after part
   is seen (what a chest holds, once it is seen where it lies) has a `what`
   of its own. Keep the salt out of every record, event, log and `hash`,
   and a bot off any roll not yet shown. The server says SHA-256 of it as
   the room opens (`match.saltCommit` on the page, `salt_commit` by each
   room in `/status.json`) and the salt once the room has closed (`revealed`
   in `/status.json`, the last 256 rooms, while the server is up), so
   whoever was told the one can hold the other to it. The match's tape has
   the salt too: `verify` plays every roll again by it, and says its
   `salt_commit`. A match in one tab has the salt of all zeros: nothing
   there is hidden from its player.
5. **`Input` is what is held, not what was pressed.** Send `fire` while the
   button is down, and in `step` act on the tick it wasn't down before.
6. **An entity keeps its number for life.** If a number is used again, or a
   thing moves somewhere at once, say so in `jumped`, or it slides across the
   map. For the player themselves it is `me_jumped`: without it they are
   drawn somewhere at once only when it is further than their own input
   has ever moved them in a second, and eased there from anything nearer.
7. **The page decides nothing.** It draws what `match.frame()` returns.

## Making it another game

- `game/src/lib.rs`: your type, its `NAME`, and `pub use YourType as Mine`.
- `web/index.html`: the title and what's around the picture.
- `e2e/mine.mjs`: what two people should see in yours.
- `README.md`: it describes this one.

Nothing in `crates/`, `play/` or `web/netkit*.js` names the game, so none of it
needs changing.

## When something is off

- *"this page and the server are different versions of the game"*: one of them
  was built from other source. Restart `cargo play`. If the page is hosted
  apart from the server, build and upload both.
- The room closes, and the terminal says *entity N is past MAX_ENTITIES*: rule
  above.
- The player is pulled about: rule 2 or 3. `game.match.health().correction`
  should stay at 0.
- To try it on a bad line in one tab: `?ping=150&loss=0.1`.
- A player stands still on their own page though they push: the server has
  said nothing of them for about three seconds (a line down one way, a long
  tunnel), and the page moves them no further on its own guess.
  `match.health()` has `silent` (ms since the server's last word on them) and
  `stale` (true from then on): draw "reconnecting" from them if you like. Their
  input goes up all the while, nobody is removed for it, and when word comes
  they are where the server has them. A shorter outage is walked through.
- A tab out of view makes no frames, so `match.frame()` is not called and no
  input goes up (the server stands in for the player, as for any tick whose
  input did not come). It is still handed what the server sends, and acks it
  as it comes, so nothing is kept waiting for it and it misses no event,
  until it holds 1,024 that no frame has come to hear: then it acks no more,
  the server keeps another 1,024 and counts the rest, and the first frame
  back is handed those (two thousand at most, all at once) and `missed`. A
  tab the browser froze (a phone's in the background) runs nothing, acks
  nothing, and is told what it missed when it is back. `node e2e/hidden.mjs
  URL` hides a tab in a real browser and counts what it goes on sending.
- A page that stopped (a hidden tab, a long frame) or a line that held
  everything and let it go at once changes no clock: the player is aimed
  where they were, and nothing drawn goes back in time. If the server's own
  tick came late, what is drawn waits or slows for it, never steps back.
- A match online ended, or never began: the page is told why, in the
  server's words. `match.onend(why, code)` has a sentence for the player and
  a code for the page (`stopping`, `closed`, or `lost` for a line that went
  with no word); `match.onstopping(why, seconds)` comes first when the server
  was asked to stop. `connect` throws the reason a join was refused (`that
  room is full`), with `error.code` and, when the server knows, the seconds
  to wait in `error.retry`.
- A player whose line drops (a tunnel, a change of network) is out of the
  match, and someone new when they return: a lost line is a leave unless the
  game keeps seats. `const HOLD_SECS: u32 = 20;` in your `impl Game` keeps a
  seat that long after its line goes: the player stays in the game (`leave`
  is not called; each tick's input is `stand_in` of their last), their page
  dials again by itself and takes the seat back (`match.away`, `onaway`,
  `onback`), and after the hold the seat is given up as before. `cargo play
  --hold 20` tries it without changing the game. Only a line that has gone
  starts a hold: a slow or silent one is never touched. While the line is
  down and for a moment after, nothing is taken out of `match.things` (the
  same objects stay), and an act made then, or just before, is done once
  when the seat is back. Events told meanwhile are not sent: the page is
  told how many (`missed`), and `retell` says what still holds.
  `match.close()` leaves at once (with the line down, as soon as the page
  can say so). A page that is reloaded or closed is a new player; it says it
  is leaving as it goes, and if that is not heard its old seat stays taken
  until the hold is over. An address with 8 seats kept for lines that went
  (`--per-address`; this machine is let off) is seated nowhere new until one
  is free: `connect` throws with `error.code` `address_seats` and the
  seconds in `error.retry`. Taking a seat back is never refused for it.
  `node e2e/hold.mjs URL` tries all this in a real browser against `cargo
  play --hold 20`.
- A player on a line that carries less than the match sends it sees the
  match late by all that waits on the line. The room hears it in their acks
  (what they confirm was sent half a second longer ago than their line's own
  round trip) and sends them one tick in four until it has gone: they see
  the match a moment ago, less smoothly, events come with the tick that is
  sent, and nobody else is sent less. `ticks_held` in `/status.json` counts
  those ticks. A line that is far, fades or goes for a while, a slow way up
  and a tab out of view are not that, and are sent every tick. A way down
  that grew half a second longer at once reads the same, and is sent less
  for as long as it is so, to the end of the match if it stays. A line that carries less than about half of the
  match (more at 60 ticks a second) is still seconds behind: send less
  (fewer entities in `view`, fewer bits in `Entity`).
- A tape that `verify` calls cut short is of a server that was killed, a game
  that panicked (it stops before that step), a match still being played, or
  one that ended while nothing took its tape to the disk for a second
  (`tapes_failed` in `/status.json`, which also counts a file that could not
  be written). One broken off was written faster than the disk took it
  (`tapes_broken`): the match itself was not held up.
- Something was dropped, refused or cut off, and you want to know what:
  `/status.json` has a count for every cause under `counts` (and each
  room's own under its `counts`): those of a drop or a refusal stay at 0
  in an honest match. A room's ticks are there too, those `late`, those
  that `overran`, and the `worst_us` a step took lately. The
  server's terminal gets a `status:` line every ten seconds in which any of
  them moved. A room whose `step` does not come back for 3 seconds is
  `stalled` there (`new` has 10): nobody new is put in it, and nobody in it
  is removed.
- The server's network (QUIC, every player's line, the page) has two
  threads, and each room one of its own. Two carried 512 players of Tag in
  0.6 of a core with nothing late, on a four-core machine over loopback,
  which is all that was measured: `--net-threads N` (`Config::net_threads`)
  is for a machine with more players than that and cores to spare.

## Limits

A record has 32 fields at most, a room 65,536 entities, a player's datagrams
about 1.1 KB each and three a tick. If a tick doesn't fit, what waits goes
next: give what matters more weight with `put_first`. A line whose other end
takes smaller datagrams (Chromium's does not; a program's may) is sent smaller
ones, and so less a tick: `seated_narrow` in `/status.json` counts them. A
page's packet is a datagram at most too: when the last eight ticks of
`Input` and the acts still waiting come to more, it says fewer ticks again
and carries fewer acts, which wait for the next. A seat's acts are run
10 a second and 4 a tick (`ACTS_A_SECOND` and `ACTS_AT_ONCE` in your
`impl Game`); faster ones wait their turn, and none is dropped. What a seat
didn't use it keeps, up to 32 acts: those a bad line held up are done when
they come, and a seat that did nothing for 3 seconds may do 32 in a row.

Events arrive once and in order, a few thousand a second to a player if a
game tells that many. A step may tell 1,024, and a player may have 1,024
waiting: one whose page answers nothing for long enough (a tab the browser
froze, a way up that is down, while events keep coming) is not sent what
there was no room for, and is told how many in their place, once: `missed`
in what `match.frame()` returns,
`match.onmissed`, and `eventsMissed` in `match.health()`. They keep their
seat, and nobody else waits. The game's `retell` then says again what still
holds: keep it to a few events, since the word of the gap waits until all of
it fits with it, and past 1,023 the rest is not told. Past a step's 1,024,
an event told to one seat is counted for that seat alone, and one told to
all for everyone, whatever `hears` would have said. An event still on its
way is sent again each tick while its datagram has room, so a lost datagram
seldom makes one late. So an event is an instant (a sound, a flash, a line
of text): what must still be true later is a field of `Me` or an `Entity`.

There is no lag compensation, no saved games and no accounts here (a match
written down is played again from its start, on the server's machine:
nothing takes one up where it stopped, and no page plays one). Don't tell
the person there is.
