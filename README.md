# elo-netkit

Make a multiplayer game that runs in a browser. You write one game in Rust;
the kit runs it on a server, predicts it on each player's page, and can play
the whole match inside one browser tab with bots and no server at all.

```bash
git clone https://github.com/AnthonE/elo-netkit my-game && cd my-game
```

```bash
rustup target add wasm32-unknown-unknown
```

```bash
cargo play
```

Open <http://127.0.0.1:8080> in two windows and press **Play online**. You
need [Rust](https://rustup.rs) and nothing else (on Windows its installer adds
the build tools it wants).

What you get is tag, with coins to pick up, a shield to buy with them, and
grass to hide in. It's a toy: it uses each part of the kit once, and is there
to be replaced.

## Making it yours

| file | what |
|---|---|
| `game/src/lib.rs` | **the game**: its state, one step, what each player sees, a bot |
| `web/main.js` | what it looks like (three.js; use anything that draws) |
| `web/index.html` | the page around it |

A thing that crosses the network is declared once, with how many bits it
deserves:

```rust
record! {
    pub struct Thing {
        kind: bits(1),
        x: range(-24.0, 24.0, 13),
        y: range(-24.0, 24.0, 13),
        it: flag,
    }
}
```

From that the kit packs it, sends only what changed, smooths it between
ticks, and hands it to your page by name:

```js
const { me, things, events } = match.frame({ x: 1, y: 0 });
for (const [id, t] of things) draw(id, t.kind, t.x, t.y);
match.act({ what: BUY_SHIELD });   // something done once
```

The rest is the `Game` trait: `step` moves everything, `view` says what a
player may see, `predict` is the part of `step` a player's page runs early,
and `bot` plays an empty seat. [`crates/sim/src/lib.rs`](crates/sim/src/lib.rs)
describes each in a few lines.

**With an AI:** open this folder in Claude Code, Codex or the like and say
what you want to play. [`AGENTS.md`](AGENTS.md) tells it the rules.

## What it does for you

- **You move at once.** Your page runs your own movement ahead of the server,
  with the server's own code. In the tests, over a line with 100 ms there and
  back that loses one datagram in twenty, the page's guess matched the server
  to the bit.
- **Everyone else moves smoothly**, a little in the past, more so on a rough
  line.
- **Hidden things stay hidden.** What `view` leaves out never leaves the
  server, so there is nothing on the page for a cheat to find.
- **Presses and events arrive once, in order**, however many packets are lost.
  A page that answered nothing for so long that the server stopped keeping
  events for it is told how many it missed; nobody is dropped for it.
- **A dropped line needn't end a match.** A game that sets `HOLD_SECS` keeps a
  player's seat that long after their line goes: their page dials again and
  they are back in it, as they were. (Off unless the game asks.)
- **Small.** Tag's game and netcode are 54 KB gzipped. Watching 23 others move
  is about 5 KB/s.
- **Quick.** A room allocates nothing once it's made. 200 bots in nine rooms on
  a 4-core machine: no step late, the longest 1.5 ms of the 33 it has.

It is a server that decides everything and players who send only what they
hold, over WebTransport. It suits action games of up to a few dozen a room.
It has no lag compensation, so a fast shooter needs more than this.

## Commands

| | |
|---|---|
| `cargo play` | build the page, start the server |
| `cargo play check` | lint, tests, and that the browser's build plays the same match as this machine (needs [Node](https://nodejs.org)) |
| `cargo play swarm 100` | a hundred players with no page, against a server that's running |
| `cargo play --tapes DIR` | the same, and every match written down in DIR as it is played |
| `cargo play verify DIR` | each of those played again on this build: the second in which one first differs, if any does |
| `cargo play pack` | a folder to hand someone: the server, and the page it opens |
| `cargo play help` | the options |

To try it on a bad line in one tab: `?ping=150&loss=0.1` on the page.

## Putting it online

**The page** (`web/`) goes on any host: GitHub Pages, itch.io, your own. By
itself it plays in the tab with bots.

**The server** needs a machine with an open UDP port. Browsers only connect
from an `https` page, so put the page's half behind a proxy that has a
certificate, and tell it the name players connect to:

```bash
cargo play --udp 4433 --host play.example.com
```

A page hosted elsewhere finds it with `?server=https://play.example.com/`.
Upload a new page whenever you update the server: they check that they play by
the same rules, and a page that doesn't is told so.
Players meet by a code: `?online&room=our-room`.

**To update it**, ask it to stop as your tools do (SIGTERM from systemd, Docker
or `kill`; Ctrl-C in a terminal). Nobody new is seated from then, everyone
playing is told at once, their matches go on for `--grace` seconds (5; or until
they have all gone), and then each page is told why its line closed. Ask twice
and it stops there and then. A match is not carried over to the new server.

**On [Elo Pros](https://elopros.com)** you can list it free and keep all of
what a copy sells for. `/status.json` is already what the store counts players
from. It also counts everything the server drops, refuses or ends, by its
cause, and how each room's ticks are going.

## What's in it

| crate | what | can be used alone |
|---|---|---|
| `wire` | records, bits, acks, packets. No std, no allocation | yes |
| `sim` | the `Game` trait, maths and dice that agree on every machine | |
| `room` | one match, with no thread, socket or clock | |
| `client` | a player's half: clock, prediction, smoothing. No engine | |
| `net` | the server, and a native client for bots and agents | |
| `web` | the game as one plain WebAssembly file, no `wasm-bindgen` | |
| `alloc` | a counting allocator, to prove a step allocates nothing | yes |

To use one in a project of your own:

```toml
netkit-wire = { git = "https://github.com/AnthonE/elo-netkit" }
```

Nothing here knows about Bevy, three.js or any engine. To use Bevy or your own
renderer, drive `client` directly: bytes in, bytes out, and what to draw.

It comes out of [Eloram](https://github.com/AnthonE/Eloram),
[Before Colony](https://github.com/AnthonE/Before-Colony) and
[Gates](https://github.com/AnthonE/Gates), which each had their own copy.
MIT ([LICENSE](LICENSE)); what else is in the box is in [NOTICE](NOTICE).
