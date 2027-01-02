// A match in a worker: what a server does, for one player and their bots.
import { open } from "./netkit.js";

let game = null;
let seat = 0;
const waiting = [];
const now = () => performance.now() / 1000;

// What goes wrong here is thrown where the page hears it (its `worker.onerror`): a promise that
// fails in a worker is told to nobody.
onmessage = ({ data }) => {
  if (data.module) start(data).catch((e) => setTimeout(() => { throw e; }));
  else if (game) take(data);
  else waiting.push(data);
};

function take(b) {
  game.bytes().set(b);
  game.nk.nk_room_receive(seat, b.length, now());
}

async function start({ module, seed, bots, hz }) {
  const g = await open(module);
  g.nk.nk_room_new(seed, bots);
  seat = g.nk.nk_room_join();
  game = g;
  postMessage({ seat });
  waiting.splice(0).forEach(take);
  let next = now();
  const step = () => {
    // A tab that slept carries on from now; it doesn't race to catch up.
    if (now() - next > 0.5) next = now();
    while (now() >= next) {
      const n = g.nk.nk_room_step(now());
      for (let k = 0; k < n; k++) {
        const b = g.bytes().slice(0, g.nk.nk_room_mail(k) & 0xffff);
        // With when it left, on a clock the page shares: a page that is busy reads it late, and
        // must not take that for the line's doing.
        postMessage({ b, at: performance.timeOrigin + performance.now() }, [b.buffer]);
      }
      next += 1 / hz;
    }
    setTimeout(step, Math.max(0, (next - now()) * 1000 - 1));
  };
  step();
}
