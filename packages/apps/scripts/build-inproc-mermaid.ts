/**
 * Bundle the parse-only mermaid check (`src/inproc-mermaid.ts`) into ONE runtime-neutral classic script for a
 * bare deno_core isolate (no window/document, no node:/bun: modules):
 *
 *   bun run scripts/build-inproc-mermaid.ts               → dist/theuth-mermaid-inproc.js (minified IIFE)
 *   bun run scripts/build-inproc-mermaid.ts --no-minify
 *   bun run scripts/build-inproc-mermaid.ts --out <file>
 *
 * mermaid 13 pulls in no DOM or render-only library on its parse path, so nothing is aliased. The build fails
 * when the output names a `node:`/`bun:` module, a `require(` call, jsdom, DOMPurify, or React.
 */
import { mkdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { localInputs, writeInputs } from "./bundle-inputs.ts";

const pkgDir = join(import.meta.dir, "..");
const minify = !process.argv.includes("--no-minify");
const outIdx = process.argv.indexOf("--out");
const outfile = outIdx !== -1 ? process.argv[outIdx + 1]! : join(pkgDir, "dist", "theuth-mermaid-inproc.js");

const options: Bun.BuildConfig = {
  entrypoints: [join(pkgDir, "src", "inproc-mermaid.ts")],
  target: "browser",
  format: "iife",
  define: { "process.env.NODE_ENV": "'production'" },
};

mkdirSync(dirname(outfile), { recursive: true });
const probe = await Bun.build({ ...options, minify: false });
if (!probe.success) throw new AggregateError(probe.logs, "inproc mermaid bundle failed");
const text = await probe.outputs[0]!.text();
const modules = [...new Set([...text.matchAll(/^\s*\/\/ node_modules\/((?:@[^/]+\/)?[^/\n]+)/gm)].map((m) => m[1]!))].sort();
for (const forbidden of ["react", "react-dom", "jsdom", "dompurify"]) {
  if (modules.includes(forbidden)) throw new Error(`inproc mermaid bundle must not contain ${forbidden}`);
}
// A bare `require(` call; lodash's guarded `freeModule.require("util")` probe (a member call) is inert here.
const builtins = [...text.matchAll(/["'](node:[a-z_/]+|bun:[a-z_]+)["']|(?<![.\w$])require\(/g)].map((m) => m[0]);
if (builtins.length) throw new Error(`inproc mermaid bundle references runtime built-ins: ${[...new Set(builtins)].join(", ")}`);

const out = await Bun.build({ ...options, minify });
if (!out.success) throw new AggregateError(out.logs, "inproc mermaid bundle failed");
if (out.outputs.length !== 1) throw new Error(`expected one output file, got ${out.outputs.map((o) => o.path).join(", ")}`);
await Bun.write(outfile, out.outputs[0]!);
await writeInputs(outfile, localInputs(text, pkgDir));
console.error(`built ${outfile}: ${Bun.file(outfile).size} bytes, ${modules.length} packages:\n  ${modules.join("\n  ")}`);
