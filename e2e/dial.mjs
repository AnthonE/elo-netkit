// The page's dial, with no browser and no server: a transport that answers as this file says.
// What it holds: a server that answers nothing, at any step, is given up on in time, with words a
// player can act on and the line closed; and one that answers, however slowly inside that time,
// is never given up on.   node e2e/dial.mjs
import assert from "node:assert/strict";
import { dial } from "../web/netkit.js";

// The fault this is here for is waiting without end, so this test may not either.
setTimeout(() => (console.error("the page's dial never gave up: it has no deadline"), process.exit(1)), 20_000);

const wait = (ms) => new Promise((ok) => setTimeout(ok, ms));
const never = new Promise(() => {});
const kit = { rules: "00000000000000aa" };
const site = { rules: kit.rules, port: 4433, host: null, cert: null };

/** A server, as the page meets it: each step answers after so many ms, or never (`null`). */
function server({ json = 0, body = 0, status = 200, ready = 0, answer = 0, says = { seat: 3, room: "abcd" } }) {
  const made = [];
  globalThis.location = { href: "http://127.0.0.1:8080/" };
  globalThis.fetch = async (_, { signal }) => {
    const aborted = new Promise((_, no) => (signal.onabort = () => (made.aborted = true, no(new Error("aborted")))));
    await Promise.race([json === null ? never : wait(json), aborted]);
    // (The body comes after the headers, in its own time; an abort ends the wait for it too.)
    const read = async () => (await Promise.race([body === null ? never : wait(body), aborted]), site);
    return { ok: status === 200, status, json: read };
  };
  globalThis.WebTransport = class {
    constructor(url) {
      this.url = url;
      this.shut = false;
      this.ready = ready === null ? never : wait(ready);
      this.closed = never;
      made.push(this);
    }
    async createBidirectionalStream() {
      const line = new TextEncoder().encode(JSON.stringify(says) + "\n");
      return {
        writable: new WritableStream(),
        readable: new ReadableStream({
          start: async (c) => answer !== null && (await wait(answer), c.enqueue(line)),
        }),
      };
    }
    close() {
      this.shut = true;
    }
  };
  return made;
}

/** Dials with a short deadline. How it ended, how long it took, and the transports it made. */
async function dialled(how, timeout = 0.4) {
  const made = server(how);
  const began = performance.now();
  const ended = await dial(kit, "/", { timeout }).then(
    (ok) => ({ ok }),
    (error) => ({ error }),
  );
  return { ...ended, took: performance.now() - began, made };
}

// A UDP port that drops everything: the browser's `ready` never settles. The page gives up at its
// deadline, says which port, and leaves no transport open behind it.
{
  const { error, took, made } = await dialled({ ready: null });
  assert.match(error?.message ?? "it never gave up", /UDP port 4433 .* may be blocked/);
  assert.ok(took >= 350 && took < 2000, `gave up after ${took} ms of 400`);
  assert.ok(made[0].shut, "the transport was left open");
}
// A server that is up and stuck: the connection is made and no seat ever comes.
{
  const { error, took, made } = await dialled({ answer: null });
  assert.match(error?.message ?? "it never gave up", /gave no seat/);
  assert.ok(took < 2000 && made[0].shut);
}
// Nothing at the page's own address.
{
  const { error, took, made } = await dialled({ json: null });
  assert.match(error?.message ?? "it never gave up", /no answer from 127\.0\.0\.1:8080/);
  assert.ok(took < 2000 && made.length === 0);
}
// The headers of netkit.json come and its body never does: that is no answer too, and the request
// is not left open behind it.
{
  const { error, took, made } = await dialled({ body: null });
  assert.match(error?.message ?? "it never gave up", /no answer from 127\.0\.0\.1:8080/);
  assert.ok(took >= 350 && took < 2000, `gave up after ${took} ms of 400`);
  assert.ok(made.aborted && made.length === 0, "the request was left open");
}
// Nothing of ours at that address is said as that, at once.
{
  const { error, took } = await dialled({ status: 404 });
  assert.equal(error?.message, "no server there (404)");
  assert.ok(took < 300);
}
// The deadline is for the whole of it: three slow steps that each fit, and together do not.
{
  const { error, took } = await dialled({ json: 250, ready: 250, answer: 250 }, 0.6);
  assert.ok(error && took < 2000, "each step was given the whole time again");
}
// A server that answers is never given up on: at once, or slowly inside the time.
for (const how of [{}, { json: 40, body: 40, ready: 100, answer: 100 }]) {
  const { ok, error, made } = await dialled(how);
  assert.equal(error, undefined, `an honest server was given up on: ${error?.message}`);
  assert.deepEqual(ok.answer, { seat: 3, room: "abcd" });
  assert.equal(made[0].url, "https://127.0.0.1:4433/play");
  assert.ok(!made[0].shut, "a player's line was closed under them");
  // And nothing is left to fire on a player who is in: well past the deadline, the line is theirs.
  await wait(500);
  assert.ok(!made[0].shut, "the deadline closed a line that had connected");
}
// What a server says is wrong is still said in its words, and the line put away.
{
  const { error, made } = await dialled({ says: { error: "that room is full" } });
  assert.equal(error?.message, "that room is full");
  assert.ok(made[0].shut);
}
console.log("the page's dial: ok");
process.exit(0);
