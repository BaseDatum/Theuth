/**
 * The DOM-free half of the mermaid check: run `parse`, map a throw to `{line, message}`. Shared by the
 * in-process bundle (`inproc-mermaid.ts`, crates/app-js) and the jsdom reference that records the parity golden
 * file (`test-inproc/mermaid-corpus/jsdom-check.ts`), so both answer identically for the same parser.
 */
import type { MermaidError } from "./protocol.ts";

export type MermaidParser = { parse(text: string): Promise<unknown> };

export type MermaidAnswer = { ok: true } | { ok: false; errors: MermaidError[] };

/** mermaid's messages read `Error at line 4, column 3: …`; a later `Note at line N` points at a related place. */
const LINE = /\bline (\d+)/i;
/** Messages carry a source excerpt and an `Expected:` list; the model needs the location and the head of it. */
const MAX_MESSAGE = 400;

/** mermaid's `initialize` options for a parse-only check. */
export const MERMAID_CONFIG = {
  startOnLoad: false,
  securityLevel: "strict",
  htmlLabels: false,
} as const;

/** `{ok:true}`, or `{ok:false}` with mermaid's message and line. */
export async function answer(parser: MermaidParser, source: string): Promise<MermaidAnswer> {
  try {
    await parser.parse(source);
    return { ok: true };
  } catch (e) {
    const raw = (e instanceof Error ? e.message : String(e)).trim();
    const message = raw.length > MAX_MESSAGE ? `${raw.slice(0, MAX_MESSAGE)}…` : raw;
    const m = LINE.exec(message);
    const line = m ? Number(m[1]) : null;
    return { ok: false, errors: [{ line, message }] };
  }
}
