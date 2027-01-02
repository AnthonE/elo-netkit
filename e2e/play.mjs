// The kit, in real browsers: two people in one room, someone leaving, and one alone with no
// network. None of it knows what the game is. `mine.mjs` beside it is the part that does.
//   cargo play --http 127.0.0.1:8123 --udp 4533 &   then   node e2e/play.mjs http://127.0.0.1:8123/
import assert from "node:assert/strict";
import { createRequire } from "node:module";
import mine from "./mine.mjs";

const { chromium } = createRequire(import.meta.url)("playwright");
const url = process.argv[2] ?? "http://127.0.0.1:8080/";
const browser = await chromium.launch({ args: ["--enable-unsafe-swiftshader"] });
const wait = (ms) => new Promise((ok) => setTimeout(ok, ms));

async function page(query, context) {
  const p = await (context ?? (await browser.newContext({ viewport: { width: 640, height: 400 } }))).newPage();
  p.wrong = [];
  p.on("pageerror", (e) => p.wrong.push(String(e)));
  p.on("console", (m) => m.type() === "error" && p.wrong.push(m.text()));
  await p.goto(url + query);
  await p.waitForFunction(() => globalThis.game?.match?.me, null, { timeout: 60000 }).catch(async () => {
    const shown = await p.evaluate(() => document.body.innerText).catch(() => "nothing: it is stuck");
    throw new Error(`the match never began on ${query || "a page alone"}. It says: ${shown}\n${p.wrong.join("\n")}`);
  });
  return p;
}

/** What a page has now: `where`, `room`, `seat`, `me`, `health` and `things`. */
const look = (p) =>
  p.evaluate(() => {
    const { where, room, seat, me, things } = game.match;
    return { where, room, seat, me: { ...me }, health: game.match.health(), things: [...things.values()].map((t) => ({ ...t })) };
  });

/** Steers with the arrow keys until `there(me)`: `way(me)` is the direction to go, [x, y]. */
async function steer(p, way, there, seconds = 40) {
  const down = new Set();
  const key = async (k, on) => {
    if (on === down.has(k)) return;
    on ? down.add(k) : down.delete(k);
    await (on ? p.keyboard.down(k) : p.keyboard.up(k));
  };
  let ok = false;
  for (let k = 0; k < seconds * 20 && !ok; k++) {
    const { me } = await look(p);
    ok = there(me);
    const [x, y] = ok ? [0, 0] : way(me);
    await key("ArrowRight", x > 0.3);
    await key("ArrowLeft", x < -0.3);
    await key("ArrowDown", y > 0.3);
    await key("ArrowUp", y < -0.3);
    await wait(50);
  }
  assert.ok(ok, "never got there");
}

/** Waits for `is()` to be true. A slow machine is late, never wrong: no fixed waits for a result. */
async function until(is, what, seconds = 15) {
  for (const end = Date.now() + seconds * 1000; ; await wait(100)) {
    if (await is()) return;
    assert.ok(Date.now() < end, `it never came to be: ${what}`);
  }
}

// A room of this run's own: whoever the last one left behind may still be in theirs.
const room = `e2e-${Date.now().toString(36)}`;
const [a, b] = await Promise.all([page(`?online&room=${room}`), page(`?online&room=${room}`)]);
const [sa, sb] = [await look(a), await look(b)];
for (const s of [sa, sb]) assert.deepEqual([s.where, s.room], ["online", room]);
assert.notEqual(sa.seat, sb.seat);
await until(async () => (await look(a)).health.snapshot > sa.health.snapshot + 30, "snapshots keep coming");
const later = await look(a);
assert.ok(later.health.input > later.health.snapshot, "and the player runs ahead of them");
console.log("online:", JSON.stringify(later.health));
await assert.rejects(a.evaluate(() => game.match.frame({ no_such_field: 1 })), /no field "no_such_field"/);

await mine({ a, b, look, steer, until });

// One goes, and their seat is someone else's to take.
await a.close();
await until(async () => (await (await fetch(url + "status.json")).json()).players === 1, "the server saw them go");
const c = await page(`?online&room=${room}`);
assert.equal((await look(c)).seat, sa.seat, "the seat is free again");
assert.deepEqual([a.wrong, b.wrong, c.wrong], [[], [], []]);
await Promise.all([b.close(), c.close()]);

// Alone, with the network cut once the page is in: the match is in the tab.
const context = await browser.newContext({ viewport: { width: 640, height: 400 } });
const d = await page("", context);
await context.setOffline(true);
const before = await look(d);
await until(async () => (await look(d)).health.snapshot > before.health.snapshot + 40, "it plays on with no network");
assert.equal((await look(d)).where, "local");
await d.evaluate(() => game.play(true));
await wait(300);
assert.equal((await look(d)).where, "local", "and when there's no server to go to");

// The match in the tab fails (a game that panics does this to its worker; here, a packet the
// worker has no room for): the page is told why, and what it says of it stays up, with the same
// match and no other begun. The network is back first: cut, a page that began another could not
// fetch its worker, and would say so in much the same words. And a worker that fails before
// there is a match: `local` says why.
await context.setOffline(false);
const match = await d.evaluateHandle(() => game.match);
await d.evaluate(() => void game.match.line.send(new Uint8Array(70_000)));
const said = () => d.evaluate(() => document.getElementById("said").textContent);
await until(async () => /^The match stopped: .*RangeError/.test(await said()), "the page says the match stopped");
await wait(4500);
assert.match(await said(), /^The match stopped: .*RangeError/, "and leaves it said");
assert.ok(await d.evaluate((m) => game.match === m && !m.open, match), "with nothing begun again");
// (A worker the page never hears of would leave `local` unsettled: that fails here, in 10 s.)
const never = (module) =>
  d.evaluate(async (bytes) => {
    const { local } = await import("./netkit.js");
    const module = bytes && new WebAssembly.Module(new Uint8Array(bytes));
    const began = local({ module, hz: 30 }).then(() => "a match", (e) => e.message);
    return Promise.race([began, new Promise((done) => setTimeout(done, 10_000, "nothing was said"))]);
  }, module);
// (Its script can't be had with the network cut; then a module that is no game.)
await context.setOffline(true);
assert.equal(await never(), "the match stopped: its worker did not load");
await context.setOffline(false);
assert.match(await never([0, 97, 115, 109, 1, 0, 0, 0]), /^the match stopped: .*TypeError/);
await browser.close();
console.log("all good");
