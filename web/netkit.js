// The page's side of the kit. Three things to know:
//
//   const kit = await load("pkg/game.wasm");
//   const match = await local(kit);              // the whole match in this tab, with bots
//   const match = await connect(kit, "/");       // or a server's
//
//   // every frame:
//   const { me, things, events } = match.frame({ x: 1, y: 0 });
//
//   match.act({ what: 2 });                      // something done once: buy this, pick that
//
// `me` is you, `things` a Map of everything else you can see by its number, and `events` what has
// happened since the last frame, each once and in order. Their fields are the ones your game's records declare, as numbers
// (a `flag` is 0 or 1); a name none of them has is an error. `kit.facts` has the numbers the game
// shares with the page (`PAGE`).
//
// `match.health()` says how the line is: among the rest, `silent` (ms since the server last said
// where this player is) and `stale` (that word is about three seconds old or more: `me` is then
// moved no further by the page itself until word comes, and a page may say the line is bad;
// nobody is removed for it).
//
// A tab out of view makes no frames, so it holds nothing and sends no input (the server stands in
// for its player, as for any input that did not come); it is still handed what the server sends,
// and says each time what it has, so nothing is kept waiting for it and it misses nothing: until
// 1,024 events wait for a frame to hear them, from when it says no more, and is told on its
// first frame back how many it missed past what was kept (`missed`, below). That
// needs the page to run when a datagram comes, which browsers let a hidden tab do: what they stop
// there is `requestAnimationFrame`, and timers, which come once a second and after some minutes
// once a minute. A tab the browser has frozen or put to sleep (a phone's in the background, a
// desktop's saving memory or power) runs nothing at all, and says nothing until it is back.
//
// If the server ever had more events for this player than it keeps for one (the tab was frozen for
// a long while, say), the ones it had no room for are not sent and the page is told how many:
// `frame()`'s `missed` is that count for the frame it is learnt in (0 otherwise), `match.onmissed`
// is called with it, and `match.health()` has the totals. Nobody is dropped for it. An event is an
// instant: draw what lasts from `me` and `things`, and a missed one leaves nothing wrong.
//
// When a match on a server ends, `match.onend(why, code)` is called once: `why` is a sentence for
// the player, the server's own when it said one ("the server is stopping", "the match closed"),
// and `code` tells them apart for the page ("stopping", "closed", or "lost" for a line that went
// with no word). Before a server stops it says so: `match.onstopping(why, seconds)`, and
// `match.stopping` after. `connect` throws an Error whose message is the reason, in the server's
// words when it refused ("that room is full"); `error.code` is then its code ("room_full",
// "server_full", "address_rooms", "address_seats", "not_answering", "stopping", "other_rules")
// and `error.retry` the seconds to wait before asking again, when the server knows.
//
// A game that keeps seats (`HOLD_SECS` in its `impl Game`) gets its player back after a line
// that dropped: the page dials again by itself, for as long as the seat is kept, and takes the
// seat back with the token it was given. The match object is the same one throughout, and what
// `frame()` returns goes on from where the server has it: `match.away` is true meanwhile,
// `match.onaway(seconds)` and `match.onback()` say when. Nothing is taken out of `things` while
// the line is down or for a moment after (the new line tells everything again, which takes a
// round trip): what was drawn stays, as the same objects. An act made just before the line went,
// or while it is down, is kept and done once when the seat is back. `onend` comes only if the
// seat could not be had back in time. `match.close()` leaves for good: that seat is not kept
// (called while the line is down, the page says so to the server as soon as it can be reached,
// or the hold runs out, whichever is first). A page that is closed or reloaded says it is
// leaving too, as it goes.

const now = () => performance.now() / 1000;

/** Loads a game's WebAssembly. */
export async function load(url) {
  const res = await fetch(url);
  if (!res.ok) throw new Error(`${url}: ${res.status}`);
  const module = await WebAssembly.compile(await res.arrayBuffer());
  const { schema, nk } = await open(module);
  const rules = BigInt.asUintN(64, nk.nk_rules()).toString(16).padStart(16, "0");
  return { module, rules, ...schema };
}

/** One instance of the game: its functions, its shared memory, and what its records are. */
export async function open(module) {
  const { exports: nk } = await WebAssembly.instantiate(module, {});
  const at = { bytes: nk.nk_bytes(), floats: nk.nk_floats() };
  // Memory that grew is another buffer, so look each time.
  const bytes = () => new Uint8Array(nk.memory.buffer, at.bytes, 65536);
  const floats = () => new Float32Array(nk.memory.buffer, at.floats);
  const schema = JSON.parse(new TextDecoder().decode(bytes().slice(0, nk.nk_schema())));
  return { nk, bytes, floats, schema };
}

/**
 * A match in this tab, in a worker: the server's own code, with bots in the empty seats. No network.
 * `ping` (ms, there and back) and `loss` (0 to 1) make it as bad as a real line, to try things on.
 */
export async function local(kit, { seed = Date.now(), bots = true, ping = 0, loss = 0 } = {}) {
  const worker = new Worker(new URL("./netkit-worker.js", import.meta.url), { type: "module" });
  worker.postMessage({ module: kit.module, seed: seed >>> 0, bots, hz: kit.hz });
  const line = {
    send: (b) => over(() => worker.postMessage(b, [b.buffer])),
    close: () => worker.terminate(),
  };
  // `left` is when it set off, in `now()`'s seconds: it has come when the line would have
  // brought it, however long after that the page gets round to it.
  const over = (deliver, left = now()) => {
    if (loss && Math.random() < loss) return;
    const ms = ping ? (ping / 2) * (0.8 + 0.4 * Math.random()) : 0;
    const came = () => deliver(Math.min(now(), left + ms / 1000));
    if (ping) setTimeout(came, ms);
    else came();
  };
  // A worker that failed is stopped a moment after, not here: stopped as its error is heard, the
  // browser never reports it, and the stack in the console is all that says where a game failed.
  const stop = () => setTimeout(() => worker.terminate());
  // (A worker whose script never came has an error with no message.)
  const why = (e) => `the match stopped: ${e.message ?? "its worker did not load"}`;
  const seat = await new Promise((ok, no) => {
    worker.onmessage = (e) => ok(e.data.seat);
    worker.onerror = (e) => (stop(), no(new Error(why(e))));
  });
  const match = await Match.on(kit, line, { seat, where: "local" });
  // The worker says when each datagram left it, on its own clock: the same one as this page's
  // but for where it starts.
  const left = (at) => (at - performance.timeOrigin) / 1000;
  worker.onmessage = (e) => over((came) => match.receive(e.data.b, came), left(e.data.at));
  worker.onerror = (e) => (stop(), match.ended(why(e)));
  return match;
}

/** How long a line taken back has to show its things before those it doesn't are taken away. */
const SETTLE = 0.5;

/** How long a server has to answer when it is dialled, in seconds. */
const DIAL = 10;

/** `what`, or an error saying `late` if it hasn't come by `until` (in `now()`'s seconds). */
function by(until, what, late) {
  let timer;
  const over = new Promise((_, no) => {
    timer = setTimeout(() => no(new Error(late)), Math.max(0, until - now()) * 1000);
  });
  return Promise.race([what, over]).finally(() => clearTimeout(timer));
}

/**
 * Dials a server and says hello: its transport, its answer (`seat`, `room`), and the stream the
 * two were said on (`said()` is the server's next line on it, `say` writes one), or an error that
 * says what went wrong: in the server's own words if it refused, with its `code` and the seconds
 * to `retry` after. Nothing here waits on the server for longer than `timeout` seconds in all: a
 * UDP port that is blocked, or a server that is up and stuck, answers nothing, and a browser left
 * to itself waits on that for as long as it likes.
 */
export async function dial(kit, url = "/", { room = "", timeout = DIAL, seat, token } = {}) {
  if (!("WebTransport" in globalThis)) throw new Error("this browser can't play online (no WebTransport)");
  const until = now() + timeout;
  const asking = new AbortController();
  const where = new URL("netkit.json", new URL(url, location.href));
  // The headers and the body both: `fetch` is done at the headers, and a body that stalls after
  // them (a proxy, a phone's line going) is as much no answer as none at all.
  const at = await by(
    until,
    fetch(where, { cache: "no-store", signal: asking.signal }).then((res) => {
      if (!res.ok) throw new Error(`no server there (${res.status})`);
      return res.json();
    }),
    `no answer from ${where.host} in ${timeout} seconds: is the server up?`,
  ).catch((e) => {
    asking.abort();
    throw e;
  });
  if (at.rules !== kit.rules) {
    throw new Error("this page and the server are different versions of the game: reload, or build both again");
  }
  const host = at.host || new URL(url, location.href).hostname;
  const options = { requireUnreliable: true, congestionControl: "low-latency" };
  if (at.cert) options.serverCertificateHashes = [{ algorithm: "sha-256", value: unhex(at.cert) }];
  const wt = new WebTransport(`https://${host.includes(":") ? `[${host}]` : host}:${at.port}/play`, options);
  // However it ends, it is told through the match, or thrown from here.
  wt.closed.catch(() => {});
  try {
    const late = `no answer from the server on UDP port ${at.port} in ${timeout} seconds: the port may be blocked, on this network or at the server`;
    await by(until, wt.ready, late).catch((e) => {
      if (e.message === late) throw e;
      // Turned away before a word could be said (QUIC has no words for a page here): a server
      // with all the connections it takes, or all it takes from one address, does this.
      throw Object.assign(
        new Error("the server did not take the connection: it may be full, or have too many from your address. Try again in a moment"),
        { code: "refused" },
      );
    });
    const hello = await by(until, wt.createBidirectionalStream(), "the server didn't open a stream in time");
    const w = hello.writable.getWriter();
    const say = (words) => w.write(new TextEncoder().encode(JSON.stringify(words) + "\n"));
    // (Not waited on: a server that takes nothing is the deadline's to find, below.)
    // (With a token: for the seat that was this page's, and is kept for it.)
    say(token ? { rules: kit.rules, room, seat, token } : { rules: kit.rules, room }).catch(() => {});
    const said = lines(hello.readable);
    const answer = JSON.parse(
      (await by(
        until,
        said(),
        `the server took the connection and gave no seat in ${timeout} seconds: try again in a moment`,
      )) ?? '{"error":"the server hung up"}',
    );
    // Its reason in its own words; and for the page, which reason, and how long to wait.
    if (answer.error) throw Object.assign(new Error(answer.error), { code: answer.code, retry: answer.retry });
    return { wt, answer, said, say, done: () => w.close() };
  } catch (e) {
    try {
      wt.close();
    } catch {}
    throw e;
  }
}

/**
 * A match on a server. `url` is where `netkit.json` is served; `room` a code to play together
 * (without one, you're put with whoever is there). It is connected within `timeout` seconds
 * (ten, unless you say), or this throws an error that says why not.
 */
export async function connect(kit, url = "/", { room = "", timeout = DIAL } = {}) {
  const first = await dial(kit, url, { room, timeout });
  const { seat, room: code, token, hold = 0, salt_commit: saltCommit = "" } = first.answer;
  // (`saltCommit`: what the room says of its secret salt while the match is played. Once the
  // room has closed, `/status.json` has the salt under `revealed`, and SHA-256 of it is this.)
  const match = await Match.on(kit, null, { seat, room: code, saltCommit, where: "online" });

  // Leaving on purpose is said first, so the seat is not kept for someone who won't be back;
  // then the line is closed, heard or not. Whether it was heard: the server hangs up when it
  // hears, so a line that closed before this end closed it (and was not lost) was.
  const leave = ({ wt, say, done }) => {
    let hung = false;
    const hang = () => {
      hung = true;
      try {
        wt.close();
      } catch {}
    };
    say({ leave: true }).then(done).catch(() => {});
    setTimeout(hang, 250);
    return wt.closed.then(
      () => !hung,
      () => false,
    );
  };

  /** Puts the match on a line that has just been dialled. */
  const take = ({ wt, said, say, done }) => {
    const out = wt.datagrams.writable?.getWriter?.() ?? wt.datagrams.createWritable().getWriter();
    wt.datagrams.outgoingHighWaterMark = 8;
    const line = {
      // Never waits: a datagram there is no room for is one the next will cover.
      send: (b) => void (out.desiredSize > 0 && out.write(b).catch(() => {})),
      // (Not heard, where the seat is kept: the line was already gone, or too slow. The seat
      // would be kept for nobody, so the page dials once more to say it.)
      close: () => void leave({ wt, say, done }).then((heard) => !heard && token && hold > 0 && again()),
    };
    match.line = line;
    (async () => {
      const r = wt.datagrams.readable.getReader();
      for (;;) {
        const { value, done } = await r.read();
        if (done) break;
        if (match.line === line) match.receive(value);
      }
    })().catch(() => {});
    // What the server says after its answer comes on the same stream: that it is stopping, and
    // its last word before it closes the line. (Why a connection was closed, a browser tells no
    // page: without these every ending would read as a line that was lost.)
    (async () => {
      for (let words; (words = await said()) !== null; ) {
        let word;
        try {
          word = JSON.parse(words);
        } catch {
          continue;
        }
        if (match.line !== line) return;
        if (word.stopping) {
          match.stopping = { why: word.stopping, at: now() + (word.in ?? 0) };
          if (match.open) match.onstopping?.(word.stopping, word.in ?? 0);
        }
        if (word.bye) {
          match.ended(word.bye, word.code ?? "closed");
          // Heard: hanging up spares the server its wait for us.
          return wt.close();
        }
      }
    })().catch(() => {});
    const gone = (why) => {
      if (match.line !== line || !match.open) return;
      // The line went with no word from the server. If the seat is kept, it is taken back.
      if (token && hold > 0) again();
      else match.ended(why, "lost");
    };
    wt.closed.then(
      (c) => gone(c?.reason || "the server closed the match"),
      () => gone("the connection was lost"),
    );
  };

  /**
   * Dials again for the seat that is kept, until it is had or the hold is over. If the page
   * leaves meanwhile (`match.close()`), it goes on only to say so: the seat is the page's until
   * the server hears otherwise, and would be kept for nobody for the rest of the hold.
   */
  const again = async () => {
    if (dialling) return;
    dialling = true;
    try {
      await back();
    } finally {
      dialling = false;
    }
  };
  let dialling = false;
  const back = async () => {
    const until = now() + hold;
    if (match.open) {
      match.away = true;
      match.onaway?.(hold);
    }
    for (let pause = 0.25; now() < until; pause = Math.min(pause * 2, 2)) {
      try {
        const next = await dial(kit, url, { room: code, seat, token, timeout: Math.min(DIAL, until - now()) });
        // (Nothing is waited on between the dial and here: the match is as it was found.)
        if (!match.open) return void leave(next);
        // The server tells it all again from the start, as to a client that knows nothing,
        // and the client takes it so; but for the acts it still holds, which it is told to
        // keep. What was drawn stays up until the new line has caught up (`frame`).
        match.nk.nk_resume?.();
        take(next);
        match.away = false;
        match.settling = { since: now(), seen: 0 };
        match.onback?.();
        return;
      } catch (e) {
        // An answer that is a refusal is final: the seat was given up, or the server is
        // stopping. No answer at all is a line still down: try again while there is time.
        if (e.code && e.code !== "refused" && e.code !== "not_answering") {
          return match.ended(e.message, e.code === "seat_gone" ? "lost" : e.code);
        }
      }
      await new Promise((ok) => setTimeout(ok, Math.max(0, Math.min(pause, until - now())) * 1000));
    }
    match.ended("the connection was lost", "lost");
  };

  // A page that is going (closed, reloaded, gone elsewhere) says so, as `close()` does: the
  // server cannot tell a closed page from a lost line, and would keep the seat for it. (Not a
  // page only put aside to come back to, nor a tab in the background: those are still here.)
  // Listened for while the match is on, and no longer: it would keep the match and its game.
  match.over = new AbortController();
  const going = (e) => void (!e.persisted && match.open && match.close());
  globalThis.addEventListener?.("pagehide", going, { signal: match.over.signal });

  take(first);
  return match;
}

/** A match you're in. */
class Match {
  static async on(kit, line, about) {
    const m = new Match();
    Object.assign(m, await open(kit.module), about, { line, open: true, onend: null, onmissed: null });
    Object.assign(m, { onstopping: null, stopping: null, away: false, onaway: null, onback: null });
    // Set when the seat has just been taken back on a new line: since when, and when things
    // were first shown on it.
    m.settling = null;
    m.eventsMissed = 0;
    m.things = new Map();
    m.me = null;
    m.stats = { bytesIn: 0, bytesOut: 0, packetsIn: 0, since: now() };
    return m;
  }

  /**
   * Call once a frame with what the player holds. Returns what to draw: `me` (null until the match
   * has begun), `things`, `events`, and `missed`: how many events the server said, since the last
   * frame, that it never sent (0 but for a page that answered nothing for a long while).
   */
  frame(held = {}) {
    const t = now();
    const { nk, schema } = this;
    this.#write(schema.input, held);
    if (nk.nk_update(t)) {
      const n = nk.nk_packet(t);
      if (n && !this.away) {
        this.stats.bytesOut += n;
        this.line.send(this.bytes().slice(0, n));
      }
    }
    const count = nk.nk_frame(t);
    const f = this.floats();
    let k = 1;
    if (f[0]) this.me = this.#read(schema.me, f, k, this.me ?? {});
    k += schema.me.length + 1;
    const first = k;
    for (let i = 0; i < count; i++) {
      const id = f[k];
      // The same thing is the same object from frame to frame, so you can hang a mesh on it.
      let thing = this.things.get(id);
      if (!thing) this.things.set(id, (thing = { id }));
      this.#read(schema.entity, f, k + 1, thing);
      k += 1 + schema.entity.length;
    }
    // While the line is down nothing new is known, and a line just taken up learns everything
    // again over its first moments: until it has (half a second of things shown, or two with
    // none to show), what was drawn is left as it was, not taken away to be made again.
    let settled = !this.away;
    if (settled && this.settling) {
      const s = this.settling;
      if (count && !s.seen) s.seen = t;
      settled = s.seen ? t - s.seen > SETTLE : t - s.since > 4 * SETTLE;
      if (settled) this.settling = null;
    }
    // Everything shown is in `things` by now, so there is something to take out only when it
    // holds more than was shown: no list of them is made on a frame nothing went.
    if (settled && this.things.size > count) {
      const here = new Set();
      for (let i = 0, at = first; i < count; i++, at += 1 + schema.entity.length) here.add(f[at]);
      for (const id of this.things.keys()) if (!here.has(id)) this.things.delete(id);
    }
    const events = [];
    while (nk.nk_event(t)) events.push(this.#read(schema.event, this.floats(), 0, {}));
    // What the server had no room to keep for this player it says so of, among the events.
    nk.nk_health();
    const missed = Math.max(0, this.floats()[7] - this.eventsMissed);
    this.eventsMissed += missed;
    if (missed) this.onmissed?.(missed);
    return { me: this.me, things: this.things, events, missed };
  }

  /**
   * Does something once (the game's `Act`): it arrives once, in order. False if it wasn't taken,
   * because the match hasn't begun or 32 are still on their way: ask again. One taken while the
   * line is down (`match.away`) waits, and is done when the seat is back.
   */
  act(what) {
    this.#write(this.schema.act, what);
    return !!this.nk.nk_act();
  }

  /** How the connection is doing. */
  health() {
    this.nk.nk_health();
    const [rtt, ahead, behind, missed, correction, snapshot, input, eventsMissed, eventGaps, silent, stale] =
      this.floats();
    const [late, noBaseline, refused] = this.floats().subarray(11, 14);
    const s = this.stats;
    const secs = Math.max(now() - s.since, 0.001);
    return {
      rtt, ahead, behind, missed, correction, snapshot, input,
      // Events the server never sent this player, and the times it said so: 0 on any line that answers.
      eventsMissed, eventGaps,
      // How long since the server last said where the player is (ms, as of the last frame), and
      // whether that is too old to go on from: `me` is then moved no further until word comes.
      silent, stale: !!stale,
      // Datagrams not taken: a newer one had been (overtaken on the line, or doubled), a change
      // against a record not kept here (0 on any line), and not a server's (0 too).
      late, noBaseline, refused,
      kbIn: s.bytesIn / secs / 1000, kbOut: s.bytesOut / secs / 1000,
    };
  }

  /** Leaves the match, for good. */
  close() {
    this.open = false;
    this.over?.abort();
    this.line?.close();
  }

  /**
   * Takes a datagram that came at `came` (`now()`'s seconds), where the page knows when: a
   * match in this tab does. Online it is read as soon as the page runs, and that is all a
   * page can know: what it reads in one go after it stopped for a while moves no clock.
   */
  receive(b, came = now()) {
    this.stats.bytesIn += b.length;
    this.stats.packetsIn++;
    this.bytes().set(b);
    this.nk.nk_receive(b.length, came);
    // With no frame lately to say it (a tab out of view), what the page has is said here: an
    // ack alone, and the acts still held. No input: none was held.
    const n = this.nk.nk_ack(now());
    if (n && this.line && !this.away) {
      this.stats.bytesOut += n;
      this.line.send(this.bytes().slice(0, n));
    }
  }

  ended(why, code) {
    if (!this.open) return;
    this.open = false;
    this.over?.abort();
    this.onend?.(why, code);
  }

  #write(fields, from) {
    for (const name in from) {
      if (fields.includes(name)) continue;
      throw new TypeError(`no field "${name}": there ${fields.length ? `is ${fields.join(", ")}` : "are none"}`);
    }
    const f = this.floats();
    for (let k = 0; k < fields.length; k++) f[k] = Number(from[fields[k]] ?? 0);
  }

  #read(fields, f, at, into) {
    for (let k = 0; k < fields.length; k++) into[fields[k]] = f[at + k];
    return into;
  }
}

const unhex = (s) => Uint8Array.from(s.match(/../g), (h) => parseInt(h, 16));

/** A stream's text a line at a time: each call is the next line, or null once it has ended. */
function lines(readable) {
  const r = readable.getReader();
  const decoder = new TextDecoder();
  let text = "";
  return async () => {
    for (;;) {
      const at = text.indexOf("\n");
      if (at >= 0) {
        const line = text.slice(0, at);
        text = text.slice(at + 1);
        return line;
      }
      const { value, done } = await r.read();
      if (done) return null;
      text += decoder.decode(value, { stream: true });
    }
  };
}
