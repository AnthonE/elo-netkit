// The page's build of the game (its path is the first argument), played by bots in Node, as one
// number. `cargo play check` compares it with this machine's own.
import { readFile } from "node:fs/promises";

const { nk_played } = (await WebAssembly.instantiate(await readFile(process.argv[2]), {})).instance.exports;
console.log(BigInt.asUintN(64, nk_played(Number(process.argv[3] ?? 3000))).toString(16).padStart(16, "0"));
