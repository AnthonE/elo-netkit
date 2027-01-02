// A tab out of view, in a real browser: its frames stop, and it goes on saying what it has, so
// the server keeps nothing waiting for it. Once online, once as a match in the tab.
//   cargo play --http 127.0.0.1:8123 --udp 4533 &   then   node e2e/hidden.mjs http://127.0.0.1:8123/
//
// The browser is Playwright's, driven here over its debugging port and not by Playwright: that
// tells every page it is in view, whatever tab is in front.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join } from "node:path";

const { chromium } = createRequire(import.meta.url)("playwright");
const url = process.argv[2] ?? "http://127.0.0.1:8080/";
const port = 9400 + (process.pid % 500);
const wait = (ms) => new Promise((ok) => setTimeout(ok, ms));
const status = async () => (await fetch(new URL("status.json", url))).json();
const profile = mkdtempSync(join(tmpdir(), "netkit-hidden-"));
const flags = ["--headless=new", "--no-first-run", "--no-sandbox", "--enable-unsafe-swiftshader"];
const chrome = spawn(
  process.env.CHROMIUM_PATH ?? chromium.executablePath(),
  [...flags, `--remote-debugging-port=${port}`, `--user-data-dir=${profile}`, "about:blank"],
  { stdio: "ignore" },
);
// The page online, to leave by before the browser is killed: a killed browser says nothing, and
// the server goes on sending to its seat until the line is given up for lost (10 s), every record
// whole since none is acked. The next run, begun meanwhile, would count those as its own.
let online = null;
const over = async (code) => {
  await Promise.race([online?.run("game.match.close(); 0").catch(() => 0), wait(1000)]);
  await wait(200);
  // Removed once the browser has gone: it writes into its folder as it goes.
  const gone = new Promise((ok) => chrome.once("exit", ok));
  chrome.kill();
  await Promise.race([gone, wait(3000)]);
  try {
    rmSync(profile, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
  } catch {
    // A folder left in the temporary directory is not the test's failing.
  }
  process.exit(code);
};
setTimeout(() => (console.error("a hidden tab: the test never finished"), over(1)), 120_000);
const debug = (path, method = "GET") => fetch(`http://127.0.0.1:${port}/json/${path}`, { method });

/** A tab at `at`: `run(js)` is what the expression comes to in it, `front()` puts it in view. */
async function tab(at) {
  const made = await (await debug(`new?${at}`, "PUT")).json();
  const ws = new WebSocket(made.webSocketDebuggerUrl);
  await new Promise((ok, no) => ((ws.onopen = ok), (ws.onerror = no)));
  const asked = new Map();
  ws.onmessage = (m) => {
    const said = JSON.parse(m.data);
    asked.get(said.id)?.(said);
  };
  let n = 0;
  const run = async (expression) => {
    const said = await new Promise((ok) => {
      asked.set(++n, ok);
      ws.send(JSON.stringify({ id: n, method: "Runtime.evaluate", params: { expression, awaitPromise: true, returnByValue: true } }));
    });
    const r = said.result;
    if (!r || r.exceptionDetails) throw new Error(`${expression}: ${JSON.stringify(said).slice(0, 300)}`);
    return r.result.value;
  };
  return { run, front: () => debug(`activate/${made.id}`) };
}

for (let tries = 0; ; tries++) {
  await wait(200);
  if (await debug("version").then((r) => r.ok, () => false)) break;
  assert(tries < 100, "the browser never opened its debugging port");
}

try {
  for (const query of ["?online", ""]) {
    const what = query ? "online" : "in the tab";
    const p = await tab(url + query);
    for (let tries = 0; !(await p.run("!!globalThis.game?.match?.me")); tries++) {
      assert(tries < 300, `${what}: the match never began`);
      await wait(200);
    }
    // Frames made, by the page's own count.
    await p.run("globalThis.frames = 0; (function tick() { frames++; requestAnimationFrame(tick); })(); 0");
    await wait(2000);
    const look = async () =>
      JSON.parse(
        await p.run(`JSON.stringify({
          hidden: document.visibilityState === "hidden", frames,
          out: game.match.stats.bytesOut, got: game.match.stats.packetsIn, health: game.match.health(),
        })`),
      );
    // Another tab in front of it: the page is out of view, and the browser tells it so.
    const other = await tab("about:blank");
    if (query) {
      online = p;
      // What the server counts is everyone's: someone else's line just lost (another test's
      // browser, killed) is waited out, as long as a lost line is kept.
      for (let tries = 0; tries < 60 && (await status()).players > 1; tries++) await wait(200);
    }
    await wait(500);
    const [a, before] = [await look(), await status()];
    assert(a.hidden, `${what}: the page is told it is hidden`);
    await wait(10_000);
    const [b, after] = [await look(), await status()];
    const [frames, got, out] = [b.frames - a.frames, b.got - a.got, b.out - a.out];
    console.log(`${what}, hidden for 10 s: ${frames} frames, ${got} datagrams taken, ${out} bytes sent`);
    assert(frames <= 2, `${what}: a hidden page makes no frames (${frames})`);
    assert(got > 250, `${what}: it is handed what comes (${got})`);
    // An ack is 13 bytes or so, and one goes for nearly every tick's datagrams.
    assert(out > 200 * 10 && out < 320 * 20, `${what}: it says what it has, and no more (${out} bytes)`);
    assert.equal(b.health.refused + b.health.noBaseline, 0);
    if (query) {
      const n = (name) => after.counts[name] - before.counts[name];
      // Nothing was kept waiting for it: no event dropped, and what it was sent were changes.
      console.log(`  the server sent ${n("records_out")} records, ${n("records_whole")} of them whole`);
      assert.equal(n("events_dropped"), 0);
      assert(n("records_whole") < n("records_out") / 4, "what it is sent goes whole");
    }
    // Back in view, it plays on.
    await p.front();
    await wait(1500);
    const c = await look();
    assert(!c.hidden && c.frames - b.frames > 10 && !c.health.stale, `${what}: back in view, it plays on`);
    void other;
  }
} catch (e) {
  console.error(e);
  await over(1);
}
console.log("a hidden tab: ok");
await over(0);
