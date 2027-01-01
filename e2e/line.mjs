// The page's line once it is in a match, with no browser and no server: a transport that does as
// this file says, and the game's WebAssembly stood in for (none of this is the game's). What it
// holds: why a match ended is what the server said, and a line that only went is said to be
// lost; a refused join is told in the server's words, with its code and its wait.
//   node e2e/line.mjs
import assert from "node:assert/strict";
import { connect } from "../web/netkit.js";

setTimeout(() => (console.error("the page's line: a test never finished"), process.exit(1)), 30_000);

const wait = (ms) => new Promise((ok) => setTimeout(ok, ms));
const text = (b) => new TextDecoder().decode(b);
const kit = { rules: "00000000000000aa", module: {} };
const site = { rules: kit.rules, port: 4433, host: null, cert: null };

// The game's module, as far as a match's line needs one: it takes what it is given and says
// nothing. (`made` counts the instances: a match taken up again is on a new one.)
const wasm = { made: 0, received: 0 };
globalThis.WebAssembly = {
  instantiate: async () => {
    wasm.made++;
    const memory = { buffer: new ArrayBuffer(1 << 18) };
    const schema = new TextEncoder().encode(JSON.stringify({ input: ["x"], act: [], me: ["x"], entity: ["x"], event: [], facts: {}, hz: 30 }));
    new Uint8Array(memory.buffer).set(schema);
    const none = () => 0;
    const exports = { memory, nk_bytes: none, nk_floats: () => 1 << 17, nk_schema: () => schema.length };
    for (const f of ["nk_update", "nk_packet", "nk_frame", "nk_event", "nk_health", "nk_act"]) exports[f] = none;
    exports.nk_receive = () => void wasm.received++;
    return { exports };
  },
};

/** A server, as the page meets it. `answers(hello, wt)` is what it says to each hello: an object
 * (its answer), or null for a connection it refuses before a word. Each transport made is kept,
 * with `tell(words)` to say a line on its stream, and `cut()` to lose the line with no word. */
function server(answers) {
  const made = [];
  globalThis.location = { href: "http://127.0.0.1:8080/" };
  globalThis.fetch = async () => ({ ok: true, status: 200, json: async () => site });
  globalThis.WebTransport = class {
    constructor() {
      const wt = this;
      made.push(wt);
      wt.heard = [];
      wt.refused = answers.length > 1 ? false : answers({ probe: true }, wt) === null;
      wt.ready = wt.refused ? Promise.reject(new Error("Opening handshake failed.")) : Promise.resolve();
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
              if (said.rules) wt.tell(answers(said, wt));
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
  const seen = { ended: [], stopping: [] };
  match.onend = (why, code) => seen.ended.push([why, code]);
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
  server(() => null);
  const began = performance.now();
  const e = await connect(kit, "/", { timeout: 2 }).then(() => null, (e) => e);
  assert.match(e?.message ?? "", /did not take the connection/);
  assert.equal(e.code, "refused");
  assert.ok(performance.now() - began < 500);
}
console.log("the page's line: ok");
process.exit(0);
