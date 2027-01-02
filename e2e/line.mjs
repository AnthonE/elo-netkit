// The page's line once it is in a match, with no browser and no server: a transport that does as
// this file says, and the game's WebAssembly stood in for (none of this is the game's). What it
// holds: why a match ended is what the server said, and a line that only went is said to be
// lost; a refused join is told in the server's words, with its code and its wait; and where seats
// are kept, a line that drops is dialled again and the seat taken back with its token, in the
// same match, for as long as the hold and no longer.
//   node e2e/line.mjs
import assert from "node:assert/strict";
import { connect } from "../web/netkit.js";

setTimeout(() => (console.error("the page's line: a test never finished"), process.exit(1)), 60_000);

const wait = (ms) => new Promise((ok) => setTimeout(ok, ms));
const text = (b) => new TextDecoder().decode(b);
const kit = { rules: "00000000000000aa", module: {} };
const site = { rules: kit.rules, port: 4433, host: null, cert: null };

// The game's module, as far as a match's line needs one: it takes what it is given and says
// nothing. (`made` counts the instances: a match taken up again is on the one it had, told to
// keep its acts, `resumed`. `things` are the numbers `nk_frame` shows, each with x = its number.)
const wasm = { made: 0, received: 0, resumed: 0, things: [] };
globalThis.WebAssembly = {
  instantiate: async () => {
    wasm.made++;
    const memory = { buffer: new ArrayBuffer(1 << 18) };
    const schema = new TextEncoder().encode(JSON.stringify({ input: ["x"], act: [], me: ["x"], entity: ["x"], event: [], facts: {}, hz: 30 }));
    new Uint8Array(memory.buffer).set(schema);
    const none = () => 0;
    const exports = { memory, nk_bytes: none, nk_floats: () => 1 << 17, nk_schema: () => schema.length };
    for (const f of ["nk_update", "nk_packet", "nk_ack", "nk_frame", "nk_event", "nk_health", "nk_act"]) exports[f] = none;
    exports.nk_receive = () => void wasm.received++;
    exports.nk_resume = () => void wasm.resumed++;
    // As the game's own does: whether there is a player, the player, how many, then each thing.
    exports.nk_frame = () => {
      const f = new Float32Array(memory.buffer, 1 << 17);
      f.set([1, 0, wasm.things.length, ...wasm.things.flatMap((id) => [id, id])]);
      return wasm.things.length;
    };
    return { exports };
  },
};

/** A server, as the page meets it. `answers(hello, n)` is what it says to the hello on the nth
 * connection; `refuses(n)`: whether that connection is turned away before a word. Each transport
 * made is kept, with `tell(words)` to say a line on its stream, `cut()` to lose the line with no
 * word, and what the page said on it in `heard`. */
function server(answers, refuses = () => false) {
  const made = [];
  globalThis.location = { href: "http://127.0.0.1:8080/" };
  globalThis.fetch = async () => ({ ok: true, status: 200, json: async () => site });
  globalThis.WebTransport = class {
    constructor() {
      const wt = this;
      made.push(wt);
      wt.heard = [];
      wt.n = made.length - 1;
      wt.ready = refuses(wt.n) ? Promise.reject(new Error("Opening handshake failed.")) : Promise.resolve();
      wt.ready.catch(() => {});
      wt.closed = new Promise((ok, no) => ((wt.hung = ok), (wt.cut = () => no(new Error("lost")))));
      wt.closed.catch(() => {});
      wt.datagrams = {
        writable: new WritableStream(),
        readable: new ReadableStream({ start: (c) => (wt.datagram = (b) => c.enqueue(b)) }),
      };
    }
    async createBidirectionalStream() {
      const wt = this;
      let told;
      wt.tell = (words) => told.enqueue(new TextEncoder().encode(JSON.stringify(words) + "\n"));
      return {
        readable: new ReadableStream({ start: (c) => void (told = c) }),
        writable: new WritableStream({
          write(chunk) {
            for (const line of text(chunk).split("\n").filter(Boolean)) {
              const said = JSON.parse(line);
              wt.heard.push(said);
              if (said.rules) wt.tell(answers(said, wt.n));
              // (As the server does: it hangs up on whoever says they are leaving.)
              if (said.leave && !wt.deaf) wt.hung({ closeCode: 0, reason: "" });
            }
          },
        }),
      };
    }
    close() {
      this.shut = true;
      this.hung({ closeCode: 0, reason: "" });
    }
  };
  return made;
}

/** Connects, and keeps how the match ends and what it was told meanwhile. */
async function playing(options = {}) {
  const match = await connect(kit, "/", { timeout: 2, ...options });
  const seen = { ended: [], stopping: [], away: 0, back: 0 };
  match.onend = (why, code) => seen.ended.push([why, code]);
  match.onaway = () => seen.away++;
  match.onback = () => seen.back++;
  match.onstopping = (why, seconds) => seen.stopping.push([why, seconds]);
  return { match, seen };
}

// The server stops with a grace: the page is told at once, plays on, and when the line closes
// the reason it shows is the server's, not "the connection was lost".
{
  const made = server(() => ({ seat: 2, room: "abcd" }));
  const { match, seen } = await playing();
  assert.deepEqual([match.seat, match.room, match.where], [2, "abcd", "online"]);
  made[0].tell({ stopping: "the server is stopping", in: 5 });
  await wait(20);
  assert.deepEqual(seen.stopping, [["the server is stopping", 5]]);
  assert.ok(match.open && !made[0].shut && match.stopping.why === "the server is stopping", "told, and still playing");
  made[0].datagram(new Uint8Array(3));
  await wait(20);
  assert.equal(wasm.received, 1, "and still hearing the match");
  made[0].tell({ bye: "the server is stopping", code: "stopping" });
  await wait(20);
  assert.deepEqual(seen.ended, [["the server is stopping", "stopping"]]);
  assert.ok(made[0].shut, "the page hangs up once it has heard");
  // The line's own closing, after, is not a second ending.
  await wait(20);
  assert.equal(seen.ended.length, 1);
}
// A room that closed says so.
{
  const made = server(() => ({ seat: 0, room: "abcd" }));
  const { seen } = await playing();
  made[0].tell({ bye: "the match closed", code: "closed" });
  await wait(20);
  assert.deepEqual(seen.ended, [["the match closed", "closed"]]);
}
// A line that goes with no word is lost, and said to be: the fallback is only for that.
{
  const made = server(() => ({ seat: 0, room: "abcd" }));
  const { seen } = await playing();
  made[0].cut();
  await wait(20);
  assert.deepEqual(seen.ended, [["the connection was lost", "lost"]]);
  // (Where no seat is kept, as here, nothing is dialled again.)
  await wait(400);
  assert.equal(made.length, 1);
}
// And a player who is only told the server will stop is not ended by being told.
{
  const made = server(() => ({ seat: 0, room: "abcd" }));
  const { match, seen } = await playing();
  made[0].tell({ stopping: "the server is stopping", in: 30 });
  made[0].tell("not words of ours");
  await wait(300);
  assert.ok(match.open && !made[0].shut && seen.ended.length === 0, "a match was ended by a notice");
}
// A refused join: the server's words, its code, and how long to wait when it says.
for (const refusal of [
  { error: "that room is full", code: "room_full" },
  { error: "the server is full", code: "server_full" },
  { error: "too many rooms were opened from your address: join one by its code, play with anyone, or try again in 12 seconds", code: "address_rooms", retry: 12 },
  { error: "too many players from your address lost their connection just now, and their seats are being kept for them: try again in 20 seconds", code: "address_seats", retry: 20 },
  { error: "the server is stopping: try again in a moment", code: "stopping", retry: 5 },
]) {
  const made = server(() => refusal);
  const e = await connect(kit, "/", { timeout: 2 }).then(() => null, (e) => e);
  assert.equal(e?.message, refusal.error);
  assert.deepEqual([e.code, e.retry], [refusal.code, refusal.retry]);
  assert.ok(made[0].shut, "a refused line was left open");
}
// A connection turned away before a word (the server's or an address's share of connections):
// said as that, at once, and not as a blocked port after ten seconds.
{
  server(() => null, () => true);
  const began = performance.now();
  const e = await connect(kit, "/", { timeout: 2 }).then(() => null, (e) => e);
  assert.match(e?.message ?? "", /did not take the connection/);
  assert.equal(e.code, "refused");
  assert.ok(performance.now() - began < 500);
}

// ── a seat that is kept ──────────────────────────────────────────────────────────────────────
const token = "00112233445566778899aabbccddeeff";
const kept = (hold) => ({ seat: 2, room: "abcd", token, hold });

// The line drops; the page dials again with its token and is back in its seat, in the same
// match, on the client it had, which is told to keep the acts it holds (the server tells it
// everything else again, and it takes that as any client takes a new seat).
{
  const made = server(() => kept(5));
  const { match, seen } = await playing({ room: "" });
  const [instances, received, resumed] = [wasm.made, wasm.received, wasm.resumed];
  made[0].cut();
  await wait(600);
  assert.equal(made.length, 2, "the page did not dial again");
  assert.deepEqual(made[1].heard[0], { rules: kit.rules, room: "abcd", seat: 2, token });
  assert.ok(match.open && !match.away && !made[1].shut);
  assert.deepEqual([seen.away, seen.back, seen.ended], [1, 1, []]);
  assert.deepEqual([wasm.made, wasm.resumed], [instances, resumed + 1], "the client, and the acts it held, were let go");
  // It hears the match on the new line, and nothing more from the old.
  made[1].datagram(new Uint8Array(3));
  made[0].datagram(new Uint8Array(3));
  await wait(20);
  assert.equal(wasm.received, received + 1);
  // And the new line is a line like the first: it can drop and be taken back too, or be told
  // goodbye, which is an ending and is not dialled past.
  made[1].cut();
  await wait(600);
  assert.deepEqual([made.length, seen.away, seen.back], [3, 2, 2]);
  made[2].tell({ bye: "the server is stopping", code: "stopping" });
  await wait(600);
  assert.deepEqual(seen.ended, [["the server is stopping", "stopping"]]);
  assert.equal(made.length, 3, "a goodbye was dialled past");
}
// The way back is down for a while (connections refused, no answer): the page keeps trying,
// and is back as soon as there is one. A bad line delays it; it does not end the match.
{
  const made = server(() => kept(5), (n) => n === 1 || n === 2);
  const { match, seen } = await playing();
  made[0].cut();
  await wait(1500);
  assert.equal(made.length, 4, `dialled ${made.length - 1} times`);
  assert.ok(match.open && !match.away);
  assert.deepEqual([seen.away, seen.back, seen.ended], [1, 1, []]);
}
// The seat was given up before the page got back: it ends, once, in the server's words.
{
  const made = server((_, n) => (n === 0 ? kept(5) : { error: "your seat was not kept: you were away too long", code: "seat_gone" }));
  const { seen } = await playing();
  made[0].cut();
  await wait(600);
  assert.deepEqual(seen.ended, [["your seat was not kept: you were away too long", "lost"]]);
  await wait(600);
  assert.equal(made.length, 2, "a final answer was dialled past");
}
// Nothing answers for the whole hold: the page gives up when the hold is over, and not before.
{
  const made = server(() => kept(1), (n) => n > 0);
  const { match, seen } = await playing();
  made[0].cut();
  await wait(700);
  assert.ok(match.open && match.away && seen.ended.length === 0, "given up inside the hold");
  await wait(700);
  assert.deepEqual(seen.ended, [["the connection was lost", "lost"]]);
  const tried = made.length;
  assert.ok(tried > 2, "it tried once and waited");
  await wait(600);
  assert.equal(made.length, tried, "it went on dialling for a seat that is gone");
}
// Leaving on purpose: said to the server, so the seat is not kept; and never dialled again.
{
  const made = server(() => kept(5));
  const { match, seen } = await playing();
  match.close();
  await wait(600);
  assert.deepEqual(made[0].heard[1], { leave: true });
  assert.ok(made[0].shut && made.length === 1 && seen.away === 0);
  assert.deepEqual(seen.ended, []);
}
// Left on purpose while the line is down: the page goes on dialling only to say so, on the
// first line that answers, so the seat is not kept for the rest of the hold for someone who
// will not be back; and it is never taken up again as a match.
{
  const made = server(() => kept(5), (n) => n === 1);
  const { match, seen } = await playing();
  made[0].cut();
  await wait(100);
  assert.ok(match.away && made.length === 2, "not yet dialling again");
  match.close();
  await wait(900);
  assert.equal(made.length, 3);
  assert.deepEqual(made[2].heard.slice(1), [{ leave: true }], "the seat was taken back and never given up");
  assert.ok(made[2].shut && match.away, "the line taken to say so was left open");
  assert.deepEqual([seen.back, seen.ended], [0, []]);
  await wait(600);
  assert.equal(made.length, 3, "it went on dialling after it had left");
}
// Left on purpose on a line that is already dead, though nothing has said so yet: the word of
// leaving goes nowhere. Where the seat is kept the page dials once more to say it, and that is
// all it does there.
{
  const made = server(() => kept(5));
  const { match, seen } = await playing();
  made[0].deaf = true;
  match.close();
  await wait(900);
  assert.equal(made.length, 2, "a leave nobody heard was left at that");
  assert.deepEqual(made[1].heard, [{ rules: kit.rules, room: "abcd", seat: 2, token }, { leave: true }]);
  assert.deepEqual([seen.away, seen.back, seen.ended, match.away], [0, 0, [], false]);
  await wait(600);
  assert.equal(made.length, 2);
}
// (Where no seat is kept, there is nothing to dial for.)
{
  const made = server(() => ({ seat: 2, room: "abcd" }));
  const { match } = await playing();
  made[0].deaf = true;
  match.close();
  await wait(600);
  assert.equal(made.length, 1);
}
// What is drawn stays drawn across a line that drops: nothing is taken out of `things` while
// it is down, nor while the new line is still telling everything again, and each thing is the
// object it was. Once the new line has shown its things for a moment, what it doesn't show goes.
{
  const made = server(() => kept(5), (n) => n === 1);
  const { match, seen } = await playing();
  wasm.things = [4, 9];
  const drawn = match.frame({}).things.get(9);
  assert.deepEqual([[...match.things.keys()], drawn], [[4, 9], { id: 9, x: 9 }]);
  made[0].cut();
  wasm.things = [];
  await wait(20);
  assert.ok(match.away && match.frame({}).things.size === 2, "the world went with the line");
  await wait(500);
  assert.deepEqual([seen.back, match.away], [1, false]);
  assert.equal(match.frame({}).things.size, 2, "the world went blank while the new line caught up");
  wasm.things = [9];
  assert.ok(match.frame({}).things.get(9) === drawn && match.things.size === 2, "a thing was made again");
  // Caught up: from here the line is believed about what is not there, as on any other frame.
  await wait(600);
  assert.deepEqual([...match.frame({}).things.keys()], [9]);
  assert.ok(match.things.get(9) === drawn);
  // (And a line with nothing to show is believed too, a little later.)
  made[2].cut();
  wasm.things = [];
  await wait(500);
  assert.equal(match.frame({}).things.size, 1);
  await wait(2100);
  assert.equal(match.frame({}).things.size, 0);
  match.close();
}
// A page that is closed or reloaded says it is leaving as it goes; one only put aside does not.
{
  const hides = [];
  const listening = () => hides.filter((h) => !h.signal?.aborted).length;
  globalThis.addEventListener = (what, f, { signal } = {}) => what === "pagehide" && hides.push({ f, signal });
  const made = server(() => kept(5));
  const { match } = await playing();
  hides.forEach((h) => h.f({ persisted: true }));
  await wait(20);
  assert.ok(match.open && made[0].heard.length === 1, "a page put aside left its seat");
  assert.equal(listening(), 1, "a match that is on listens for the page's going");
  hides.forEach((h) => h.f({ persisted: false }));
  await wait(20);
  assert.deepEqual(made[0].heard[1], { leave: true });
  await wait(600);
  assert.equal(made.length, 1, "a page that left dialled for its seat");
  // A match that is over listens no longer, or the window would keep it and its game for good:
  // one the page left, one it closed, one the server ended.
  assert.equal(listening(), 0, "a match the page left still listens for its going");
  const closed = server(() => ({ seat: 0, room: "abcd" }));
  (await playing()).match.close();
  assert.deepEqual([hides.length, listening()], [2, 0], "a match closed still listens for the page's going");
  await playing();
  assert.deepEqual([hides.length, listening()], [3, 1]);
  closed[1].tell({ bye: "the match closed", code: "closed" });
  await wait(20);
  assert.equal(listening(), 0, "a match the server ended still listens for the page's going");
  delete globalThis.addEventListener;
}
console.log("the page's line: ok");
process.exit(0);
