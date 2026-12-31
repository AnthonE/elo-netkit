// What only this game can say: two people, `a` and `b`, in one room. Write yours over it.
//   look(p)                what page p has: me, seat, things
//   steer(p, way, there)   walks p with the arrow keys until there(me)
//   until(is, what)        waits for is() to be true, and says what never was
import assert from "node:assert/strict";

export default async function ({ a, b, look, steer, until }) {
  const facts = await a.evaluate(async () => (await import("./netkit.js")).load("pkg/game.wasm").then((k) => k.facts));
  const seat = (await look(a)).seat;
  const seenByB = async () => (await look(b)).things.find((t) => t.id === seat);
  const to = (x, y) => (me) => [x - me.x, y - me.y];
  const by = (x, y, near) => (me) => Math.hypot(me.x - x, me.y - y) < near;

  // b waits in the middle; a comes near, in the open, and b sees them where they are.
  await steer(b, to(0, 0), by(0, 0, 1.5));
  await steer(a, to(5, 0), by(5, 0, 1.5));
  // (a has stopped, so once b's page has caught up the two agree.)
  await until(async () => {
    const [{ me }, seen] = [await look(a), await seenByB()];
    return seen && Math.hypot(seen.x - me.x, seen.y - me.y) < 0.1;
  }, "b sees a where a is");
  assert.ok(!(await seenByB()).bot, "and that a is a person");

  // a goes into the far grass, and b's page no longer has them at all.
  const g = facts.grass_at;
  await steer(a, to(g, g), by(g, g, 1.5));
  await until(async () => (await seenByB()) === undefined, "a is hidden from b");

  // a gathers coins and buys a shield.
  const nearest = async () => {
    const s = await look(a);
    const coins = s.things.filter((t) => t.kind === facts.COIN);
    return coins.sort((p, q) => Math.hypot(p.x - s.me.x, p.y - s.me.y) - Math.hypot(q.x - s.me.x, q.y - s.me.y))[0];
  };
  for (;;) {
    const { coins } = (await look(a)).me;
    if (coins >= facts.shield_cost) break;
    const c = await nearest();
    await steer(a, to(c.x, c.y), (me) => me.coins > coins || by(c.x, c.y, 0.8)(me));
  }
  const had = (await look(a)).me;
  await a.waitForFunction(() => game.match.me.shield === 0);
  await a.click("#buy");
  await a.waitForFunction(() => game.match.me.shield > 0, null, { timeout: 3000 });
  assert.ok((await look(a)).me.coins <= had.coins, "and paid for it");
}
