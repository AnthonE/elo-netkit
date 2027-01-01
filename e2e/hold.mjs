// A seat that is kept, in a real browser against a real server: the line is cut with no word,
// the page dials again by itself and has its seat back, and what was drawn stays drawn
// throughout. Then a player who leaves while their line is down is not kept a seat. None of it
// knows what the game is.
//   cargo play --hold 20 --http 127.0.0.1:8123 --udp 4533 &   then   node e2e/hold.mjs http://127.0.0.1:8123/
import assert from "node:assert/strict";
import { createRequire } from "node:module";

const { chromium } = createRequire(import.meta.url)("playwright");
const url = process.argv[2] ?? "http://127.0.0.1:8080/";
const browser = await chromium.launch({ args: ["--enable-unsafe-swiftshader"] });
const wait = (ms) => new Promise((ok) => setTimeout(ok, ms));
const counts = async () => (await (await fetch(url + "status.json")).json()).counts;
const players = async () => (await (await fetch(url + "status.json")).json()).players;

async function until(is, what, seconds = 15) {
  for (const end = Date.now() + seconds * 1000; ; await wait(50)) {
    if (await is()) return;
    assert.ok(Date.now() < end, `it never came to be: ${what}`);
  }
}

/** A page in a room of this run's own, whose lines can be cut: `cut()` loses the newest. */
async function page(room) {
  const p = await (await browser.newContext({ viewport: { width: 640, height: 400 } })).newPage();
  p.wrong = [];
  p.on("pageerror", (e) => p.wrong.push(String(e)));
  await p.addInitScript(() => {
    const lines = (globalThis.lines = []);
    // (And the way back can be shut for a while: `down`.)
    const fetched = fetch;
    globalThis.fetch = (...a) => (globalThis.down ? Promise.reject(new Error("down")) : fetched(...a));
    globalThis.WebTransport = class extends WebTransport {
      constructor(...a) {
        super(...a);
        lines.push(this);
      }
    };
  });
  await p.goto(`${url}?online&room=${room}`);
  await p.waitForFunction(() => globalThis.game?.match?.me && game.match.things.size > 0, null, { timeout: 60000 });
  // Every frame from here: how many things there are at the fewest.
  await p.evaluate(() => {
    const m = game.match;
    globalThis.seen = { least: m.things.size, aways: 0, backs: 0, ended: [] };
    const watch = () => {
      seen.least = Math.min(seen.least, m.things.size);
      requestAnimationFrame(watch);
    };
    watch();
    const [away, back, end] = [m.onaway, m.onback, m.onend];
    m.onaway = (s) => (seen.aways++, away?.(s));
    m.onback = () => (seen.backs++, back?.());
    m.onend = (why, code) => (seen.ended.push([why, code]), end?.(why, code));
  });
  // (What is drawn as the line goes is kept, to see after whether it is the same objects.)
  p.cut = () => p.evaluate(() => ((globalThis.drawn = new Map(game.match.things)), lines.at(-1).close()));
  return p;
}

// (Whoever a run before this one left behind is kept a seat for a while yet: wait them out.)
await until(async () => (await players()) === 0, "the server is empty to begin with", 60);
const room = `hold-${Date.now().toString(36)}`;
const before = await counts();
const a = await page(room);
assert.equal(await a.evaluate(() => typeof game.match.nk.nk_resume), "function", "this build's client cannot keep its acts");
const was = await a.evaluate(() => ({ seat: game.match.seat, things: game.match.things.size, snapshot: game.match.health().snapshot }));
assert.ok(was.things > 0);

// The line goes, with no word of leaving. The seat is kept, and the page is back in it.
await a.cut();
await until(async () => (await counts()).seats_kept === before.seats_kept + 1, "the server kept the seat");
await a.waitForFunction(() => seen.backs === 1, null, { timeout: 15000 });
await until(async () => (await a.evaluate(() => game.match.health().snapshot)) > was.snapshot + 60, "the match goes on, on the new line");
// (Past the moment a line taken back is given to show its things.)
await wait(1000);
// Of what was drawn as the line went and is drawn still, how many are the objects they were.
// (Some go out of sight and come back meanwhile, as at any time: in a few seconds of a match of
// bots, about one in seven. Made again with the line, it would be all of them.)
const kept = await a.evaluate(() => {
  const both = [...drawn].filter(([id]) => game.match.things.has(id));
  return [both.filter(([id, thing]) => game.match.things.get(id) === thing).length, both.length];
});
const now = await a.evaluate(() => ({ ...seen, seat: game.match.seat, away: game.match.away, open: game.match.open, things: game.match.things.size, lines: lines.length }));
assert.deepEqual([now.seat, now.away, now.open, now.aways, now.ended, now.lines], [was.seat, false, true, 1, [], 2]);
assert.ok(now.least >= 0.8 * was.things, `the world went blank: ${now.least} things at the fewest, of ${was.things}`);
assert.ok(kept[1] > 0 && kept[0] >= 0.6 * kept[1], `things that were drawn were made again: ${kept[0]} of ${kept[1]} are the same`);
console.log(`back in seat ${now.seat}: ${now.least} things at the fewest of ${was.things}, ${kept[0]} of ${kept[1]} the objects they were`);
const after = await counts();
assert.deepEqual([after.seats_taken_back - before.seats_taken_back, after.left - before.left, await players()], [1, 0, 1]);

// The line goes again, and this time the player leaves while it is down: the page says so on
// the first line it gets, and the seat is free long before the hold is over.
await a.evaluate(() => ((globalThis.down = true), lines.at(-1).close()));
await a.waitForFunction(() => game.match.away);
await a.evaluate(() => (game.match.close(), (globalThis.down = false)));
await until(async () => (await players()) === 0, "the seat of a player who left while away was given up", 8);
assert.deepEqual(await a.evaluate(() => [seen.backs, seen.ended]), [1, []]);
assert.deepEqual(a.wrong, []);
await browser.close();
console.log("a seat that is kept: ok");
