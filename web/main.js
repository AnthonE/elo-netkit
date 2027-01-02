// Tag's page: what the match says, drawn with three.js. Change it into your game's.
import * as THREE from "./vendor/three.module.js";
import { connect, load, local } from "./netkit.js";

// What the page is made of, before it is up: a test (or you, in the console) can ask from the start.
const game = (globalThis.game = { match: null, play: null });
const kit = await load("pkg/game.wasm");
// The game's own numbers (`PAGE` in game/src/lib.rs), so they are written once.
const { field: FIELD, radius: RADIUS, grass: GRASS, grass_at: GRASS_AT, hidden: HIDDEN, shield_cost: COST, COIN, BUY_SHIELD } =
  kit.facts;
const $ = (id) => document.getElementById(id);
const ask = new URLSearchParams(location.search);

// ── the picture ──────────────────────────────────────────────────────────────────────────────
const renderer = new THREE.WebGLRenderer({ canvas: $("view"), antialias: true });
renderer.shadowMap.enabled = true;
const scene = new THREE.Scene();
scene.background = new THREE.Color(0x14181f);
scene.fog = new THREE.Fog(0x14181f, 40, 90);
const camera = new THREE.PerspectiveCamera(50, 1, 0.1, 200);
scene.add(new THREE.HemisphereLight(0xcfe0ff, 0x30281f, 1.4));
const sun = new THREE.DirectionalLight(0xfff0d8, 2.2);
sun.position.set(12, 30, 8);
sun.castShadow = true;
sun.shadow.mapSize.set(2048, 2048);
Object.assign(sun.shadow.camera, { left: -FIELD, right: FIELD, top: FIELD, bottom: -FIELD, far: 80 });
scene.add(sun);
const ground = new THREE.Mesh(
  new THREE.BoxGeometry(FIELD * 2, 1, FIELD * 2),
  new THREE.MeshStandardMaterial({ color: 0x36536b, roughness: 0.9 }),
);
ground.position.y = -0.5;
ground.receiveShadow = true;
scene.add(ground);
const grid = new THREE.GridHelper(FIELD * 2, 24, 0x4b6d88, 0x41617a);
grid.position.y = 0.01;
scene.add(grid);

// Tall grass: a few hundred blades a patch, one draw for all of them.
const blades = new THREE.InstancedMesh(
  new THREE.ConeGeometry(0.16, 1.9, 4),
  new THREE.MeshStandardMaterial({ color: 0x4f8a55, roughness: 1 }),
  4 * 380,
);
for (let k = 0, put = new THREE.Object3D(); k < blades.count; k++) {
  const out = GRASS * Math.sqrt(Math.random());
  const a = Math.random() * 2 * Math.PI;
  put.position.set((k & 1 ? 1 : -1) * GRASS_AT + out * Math.cos(a), 0.9, (k & 2 ? 1 : -1) * GRASS_AT + out * Math.sin(a));
  put.rotation.set((Math.random() - 0.5) * 0.4, a, (Math.random() - 0.5) * 0.4);
  put.updateMatrix();
  blades.setMatrixAt(k, put.matrix);
}
blades.castShadow = true;
scene.add(blades);

const material = (color, more) => new THREE.MeshStandardMaterial({ color, roughness: 0.45, ...more });
const LOOKS = {
  me: material(0x7fe0c3),
  person: material(0xf4f1ea),
  bot: material(0x93a4bd),
  it: material(0xff7a4d),
  coin: material(0xf2c14e, { metalness: 0.4 }),
};
const ball = new THREE.SphereGeometry(RADIUS, 32, 20);
const disc = new THREE.CylinderGeometry(0.45, 0.45, 0.12, 24).rotateX(Math.PI / 2);
const bubble = new THREE.SphereGeometry(RADIUS * 1.5, 24, 16);
const glass = new THREE.MeshStandardMaterial({ color: 0x9fd8ff, transparent: true, opacity: 0.3, depthWrite: false });
const meshes = new Map();
function draw(key, x, y, look, shield) {
  let m = meshes.get(key);
  if (!m) {
    m = new THREE.Mesh(look === "coin" ? disc : ball, LOOKS[look]);
    m.castShadow = true;
    m.add(new THREE.Mesh(bubble, glass));
    scene.add(m);
    meshes.set(key, m);
  }
  m.material = LOOKS[look];
  m.position.set(x, look === "it" ? 1.05 : 0.8, y);
  m.scale.setScalar(look === "it" ? 1.3 : 1);
  if (look === "coin") m.rotation.y = performance.now() / 500 + key;
  m.children[0].visible = !!shield;
  m.seen = true;
}

// A machine that can't keep up draws less: no shadows first, then fewer pixels.
let sharp = Math.min(devicePixelRatio, 2);
const less = [
  () => (sun.castShadow = false),
  () => (sharp = Math.min(sharp, 1)),
  () => (sharp = 0.6),
];
let since = { at: performance.now(), frames: 0, slow: 0 };
function keepUp() {
  const secs = (performance.now() - since.at) / 1000;
  since.frames++;
  if (secs < 1) return;
  const slow = since.frames / secs < 40 ? since.slow + 1 : 0;
  since = { at: performance.now(), frames: 0, slow };
  if (slow < 2 || !less.length) return;
  less.shift()();
  since.slow = 0;
  fit();
}
// A tab nobody is looking at is not slow.
document.addEventListener("visibilitychange", () => (since = { at: performance.now(), frames: 0, slow: 0 }));

function fit() {
  renderer.setPixelRatio(sharp);
  renderer.setSize(innerWidth, innerHeight, false);
  camera.aspect = innerWidth / innerHeight;
  camera.updateProjectionMatrix();
}
addEventListener("resize", fit);
fit();

// ── what the player holds ────────────────────────────────────────────────────────────────────
const keys = new Set();
addEventListener("keydown", (e) => keys.add(e.code));
addEventListener("keyup", (e) => keys.delete(e.code));
addEventListener("blur", () => keys.clear());
let touch = null;
$("view").addEventListener("pointerdown", (e) => {
  touch = { id: e.pointerId, x: e.clientX, y: e.clientY, dx: 0, dy: 0 };
});
addEventListener("pointermove", (e) => {
  if (touch?.id !== e.pointerId) return;
  touch.dx = (e.clientX - touch.x) / 50;
  touch.dy = (e.clientY - touch.y) / 50;
});
for (const up of ["pointerup", "pointercancel"]) {
  addEventListener(up, (e) => {
    if (touch?.id === e.pointerId) touch = null;
  });
}
function held() {
  const on = (...codes) => (codes.some((c) => keys.has(c)) ? 1 : 0);
  const x = on("KeyD", "ArrowRight") - on("KeyA", "ArrowLeft") + (touch?.dx ?? 0);
  const y = on("KeyS", "ArrowDown") - on("KeyW", "ArrowUp") + (touch?.dy ?? 0);
  const long = Math.max(1, Math.hypot(x, y));
  return { x: x / long, y: y / long };
}

// ── the match ────────────────────────────────────────────────────────────────────────────────
async function play(online) {
  const { match } = game;
  $("play").disabled = true;
  try {
    const next = online
      ? await connect(kit, ask.get("server") ?? "./", { room: ask.get("room") ?? "" })
      : await local(kit, { ping: Number(ask.get("ping") ?? 0), loss: Number(ask.get("loss") ?? 0) });
    match?.close();
    game.match = next;
    // A match in the tab that stopped is the game's own failing, and another would stop as it
    // did: what it said stays up, and nothing is begun again.
    next.onend = (why) => {
      if (!online) return say(`${capital(why)}.`, Infinity);
      say(`${capital(why)}. Playing here instead.`);
      play(false);
    };
    next.onaway = () => say("The line dropped. Getting your seat back…");
    next.onback = () => say("Back in your seat.");
    next.onstopping = (why, seconds) => say(`${capital(why)} in ${seconds} s.`);
    $("play").textContent = online ? "Play here with bots" : "Play online";
  } catch (e) {
    if (!online) say(`${capital(e.message)}.`, Infinity);
    else say(`Can't play online: ${e.message}.`);
    if (online && !match) await play(false);
  }
  $("play").disabled = false;
}
game.play = play;
$("play").onclick = () => play(game.match?.where !== "online");
$("buy").onclick = buy;
addEventListener("keydown", (e) => e.code === "Space" && !e.repeat && buy());
function buy() {
  game.match?.act({ what: BUY_SHIELD });
}

const capital = (words) => `${words[0].toUpperCase()}${words.slice(1)}`;
let quiet = 0;
function say(text, ms = 4000) {
  $("said").textContent = text;
  quiet = performance.now() + ms;
}

const called = (seat, me) => (seat === me.seat ? "you" : `player ${seat + 1}`);
let board = 0;
const watching = new THREE.Vector3();
function frame() {
  requestAnimationFrame(frame);
  keepUp();
  const { match } = game;
  if (!match) return;
  const { me, things, events } = match.frame(held());
  if (!me) return;
  meshes.forEach((m) => (m.seen = false));
  draw("me", me.x, me.y, me.it ? "it" : "me", me.shield);
  for (const [id, t] of things) {
    if (t.kind === COIN) draw(id, t.x, t.y, "coin");
    else draw(id, t.x, t.y, t.it ? "it" : t.bot ? "bot" : "person", t.shield);
  }
  for (const [key, m] of meshes) {
    if (m.seen) continue;
    scene.remove(m);
    meshes.delete(key);
  }
  for (const e of events) say(`${called(e.by, me)} caught ${called(e.who, me)}`.replace(/^y/, "Y").replace(/^p/, "P"));
  watching.lerp(new THREE.Vector3(me.x * 0.7, 0, me.y * 0.7), 0.08);
  camera.position.set(watching.x, 26, watching.z + 20);
  camera.lookAt(watching);
  renderer.render(scene, camera);

  // Deep enough that nobody who watched them go in still sees them: only someone beside them.
  const hidden = Math.hypot(Math.abs(me.x) - GRASS_AT, Math.abs(me.y) - GRASS_AT) < HIDDEN;
  $("you").textContent = me.it ? "You're it. Catch someone!" : hidden ? "You're hidden" : "Don't get caught";
  $("buy").textContent = me.shield ? "Shielded" : `Shield: ${me.coins} of ${COST} coins`;
  $("buy").disabled = me.shield > 0 || me.coins < COST;
  if (performance.now() > quiet) $("said").textContent = "";
  if (performance.now() > board) {
    board = performance.now() + 250;
    const lead = me.best_seat === me.seat ? "you lead" : `${called(me.best_seat, me)} leads`;
    $("board").textContent = `free for ${me.score} s · ${lead} with ${me.best}`;
    const h = match.health();
    $("line").textContent = match.where === "online"
      ? `room ${match.room} · ${h.rtt.toFixed(0)} ms · ${h.kbIn.toFixed(1)} KB/s`
      : `in this tab · ${h.kbIn.toFixed(1)} KB/s`;
  }
}
await play(ask.has("online"));
frame();
