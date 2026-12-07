import { describe, expect, test } from "bun:test";
import * as Y from "yjs";
import { blocks, edit, editor, frontmatterOf, importMarkdown, isOurs, lcs, markdown, open, outline, type Open } from "../src/convert.ts";
import { domWindow } from "../src/inproc/dom.ts";
import { type DocBlock, FRAGMENT, type PartialDocBlock, parseFileBlock, parseImageBlock } from "../src/schema.ts";

/** A fresh mirror with `text` imported as a knowledge document (frontmatter on). */
async function doc(text: string, frontmatter = true): Promise<Open> {
  const o = open(new Uint8Array());
  await importMarkdown(o, text, "replace", frontmatter);
  return o;
}

const HEADER = `type: fact
title: theuth's Rust toolchain lives under rustup, not on PATH
description: "cargo/rustc are at ~/.rustup: homebrew's rustup does not proxy them"
tags:
  - rust
  - toolchain
scope: /Users/Sky.Moore/Develop/theuth
source: harvest
timestamp: 2026-09-10T09:41:03Z
extra_key: something the store never saw
`;

describe("markdown round trip per block type", () => {
  const cases: [string, string, string | RegExp][] = [
    ["paragraph", "Plain **bold** *italic* ~~strike~~ `code` [link](https://x.y/).", /\*\*bold\*\*.*\*italic\*.*~~strike~~.*`code`.*\[link\]\(https:\/\/x\.y\/\)/],
    ["heading 1", "# One", "# One"],
    ["heading 2", "## Two", "## Two"],
    ["heading 3", "### Three", "### Three"],
    ["heading 4", "#### Four", "#### Four"],
    ["heading 5", "##### Five", "##### Five"],
    ["heading 6", "###### Six", "###### Six"],
    ["bullet list", "- a\n- b\n  - nested", /[*-] a\n[*-] b\n  [*-] nested/],
    ["numbered list", "1. one\n2. two", "1. one\n2. two"],
    ["check list", "- [ ] todo\n- [x] done", /\[ \] todo\n[*-] \[x\] done/],
    ["code block", "```rust\nfn main() {}\n```", "```rust\nfn main() {}\n```"],
    ["mermaid code block keeps its info string", "```mermaid\nflowchart LR\n  A --> B\n```", "```mermaid\nflowchart LR\n  A --> B\n```"],
    ["json-render code block keeps its info string", "```json-render\n{\"root\":\"a\"}\n```", "```json-render\n{\"root\":\"a\"}\n```"],
    ["table", "| a | b |\n| --- | --- |\n| 1 | 2 |", /\| a\s+\| b\s+\|\n\| -+ \| -+ \|\n\| 1\s+\| 2\s+\|/],
    ["quote", "> quoted", "> quoted"],
    ["divider", "para\n\n---\n\npara2", /para\n\n(\*\*\*|---)\n\npara2/],
    // 71 §2.3: a board's prose anchor survives BlockNote's link gate; so does a `theuth:` note citation
    // (schema.ts allowlists the scheme, 144 §6).
    ["code: link", "See [parse()](code:crates/surface/src/lib.rs#L71-L84) and [x](theuth://notes/1).", "See [parse()](code:crates/surface/src/lib.rs#L71-L84) and [x](theuth://notes/1)."],
    ["image with relative attachment src", "![](attachments/abc.png)", "![](attachments/abc.png)"],
    ["image with alt name", "![diagram](attachments/abc123.png)", "![diagram](attachments/abc123.png)"],
    ["file with relative attachment url", "[report.pdf](attachments/a1b2c3d4e5f60708.pdf)", "[report.pdf](attachments/a1b2c3d4e5f60708.pdf)"],
    ["file without original name", "[attachments/a1b2c3d4e5f60708.zip](attachments/a1b2c3d4e5f60708.zip)", "[a1b2c3d4e5f60708.zip](attachments/a1b2c3d4e5f60708.zip)"],
  ];
  for (const [name, md, expected] of cases) {
    test(name, async () => {
      const o = await doc(md, false);
      const out = (await markdown(o)).trim();
      if (typeof expected === "string") expect(out).toBe(expected);
      else expect(out).toMatch(expected);
    });
  }

  test("a document parses to the schema's block types only", async () => {
    const o = await doc("# T\n\npara\n\n- a\n\n1. b\n\n- [ ] c\n\n```js\nx\n```\n\n| a |\n| - |\n| 1 |\n\n> q\n\n---\n", false);
    const types = blocks(o).map((b) => b.type);
    expect(types).toEqual(["heading", "paragraph", "bulletListItem", "numberedListItem", "checkListItem", "codeBlock", "table", "quote", "divider"]);
  });

  test("a ```mermaid fence imports as codeBlock{language: mermaid}, not the default language", async () => {
    const o = await doc("```mermaid\nflowchart LR\n  A --> B\n```", false);
    const b = blocks(o)[0];
    expect(b?.type).toBe("codeBlock");
    expect(b?.props).toMatchObject({ language: "mermaid" });
  });

  test("an <img src=\"attachments/abc.png\"> parses with relative url and round-trips to markdown", async () => {
    const win = domWindow();
    const g = globalThis as { window?: unknown; document?: unknown };
    const prevWin = g.window;
    const prevDoc = g.document;
    g.window = win;
    g.document = win.document;
    try {
      const parsed = editor.editor.tryParseHTMLToBlocks('<img src="attachments/abc.png" alt="shot">');
      expect(parsed).toHaveLength(1);
      expect(parsed[0]?.type).toBe("image");
      expect(parsed[0]?.props).toMatchObject({ url: "attachments/abc.png", name: "shot" });
      const md = (await editor.blocksToMarkdownLossy(parsed)).trim();
      expect(md).toBe("![shot](attachments/abc.png)");

      const bare = editor.editor.tryParseHTMLToBlocks('<img src="attachments/abc.png">');
      expect(bare[0]?.type).toBe("image");
      expect(bare[0]?.props).toMatchObject({ url: "attachments/abc.png" });
      expect((await editor.blocksToMarkdownLossy(bare)).trim()).toBe("![](attachments/abc.png)");
    } finally {
      g.window = prevWin;
      g.document = prevDoc;
    }
  });

  test("parseImageBlock reads getAttribute('src') even when el.src resolves against baseURI", () => {
    const win = domWindow();
    const img = win.document.createElement("img");
    img.setAttribute("src", "attachments/abc.png");
    img.setAttribute("alt", "clip");
    // Simulate a real browser DOM where `.src` resolves relative paths against `document.baseURI`.
    Object.defineProperty(img, "src", { value: "http://localhost:5173/notes/attachments/abc.png", configurable: true });
    expect(parseImageBlock(img)).toMatchObject({ url: "attachments/abc.png", name: "clip" });

    const fig = win.document.createElement("figure");
    const cap = win.document.createElement("figcaption");
    cap.textContent = "My caption";
    fig.appendChild(img);
    fig.appendChild(cap);
    expect(parseImageBlock(fig)).toMatchObject({ url: "attachments/abc.png", name: "clip", caption: "My caption" });
  });

  test("file block exports to [name](attachments/...) and round-trips back to a file block", async () => {
    const o = await doc("[Q3 Report.pdf](attachments/deadbeef12345678.pdf)\n", false);
    const bs = blocks(o);
    expect(bs).toHaveLength(1);
    expect(bs[0]?.type).toBe("file");
    expect(bs[0]?.props).toMatchObject({
      name: "Q3 Report.pdf",
      url: "attachments/deadbeef12345678.pdf",
    });
    expect((await markdown(o)).trim()).toBe("[Q3 Report.pdf](attachments/deadbeef12345678.pdf)");
  });

  test("inline attachment links and standalone web links stay paragraphs, not file blocks", async () => {
    const o = await doc(
      "See [Q3 Report.pdf](attachments/deadbeef12345678.pdf) for details.\n\n[Example](https://example.com/spec.pdf)\n",
      false,
    );
    const bs = blocks(o);
    expect(bs.map((b) => b.type)).toEqual(["paragraph", "paragraph"]);
  });

  test("parseFileBlock reads getAttribute('src'/'href') even when DOM properties resolve against baseURI", () => {
    const win = domWindow();

    const embed = win.document.createElement("embed");
    embed.setAttribute("src", "attachments/abc123.pdf");
    Object.defineProperty(embed, "src", { value: "http://localhost:5173/notes/attachments/abc123.pdf", configurable: true });
    expect(parseFileBlock(embed)).toMatchObject({ url: "attachments/abc123.pdf" });

    const fig = win.document.createElement("figure");
    const cap = win.document.createElement("figcaption");
    cap.textContent = "Spec";
    fig.appendChild(embed);
    fig.appendChild(cap);
    expect(parseFileBlock(fig)).toMatchObject({ url: "attachments/abc123.pdf", caption: "Spec" });

    const a = win.document.createElement("a");
    a.setAttribute("href", "attachments/abc123.zip");
    a.textContent = "archive.zip";
    Object.defineProperty(a, "href", { value: "http://localhost:5173/notes/attachments/abc123.zip", configurable: true });
    expect(parseFileBlock(a)).toMatchObject({ url: "attachments/abc123.zip", name: "archive.zip" });

    const p = win.document.createElement("p");
    p.appendChild(a);
    expect(parseFileBlock(p)).toMatchObject({ url: "attachments/abc123.zip", name: "archive.zip" });
  });
});

describe("frontmatter block", () => {
  test("import maps the header onto the first block and export writes it back first, verbatim", async () => {
    const o = await doc(`---\n${HEADER}---\n\nBody para.\n`);
    const bs = blocks(o);
    expect(bs[0]?.type).toBe("frontmatter");
    // The prop holds the header without its trailing newline; export adds it back.
    expect(frontmatterOf(bs)).toBe(HEADER.trimEnd());
    const out = await markdown(o);
    expect(out.startsWith(`---\n${HEADER}---\n`)).toBe(true);
    expect(out).toContain("Body para.");
    // Every Meta key, the tags list and the unknown key survive.
    for (const k of ["type:", "title:", "description:", "tags:", "  - rust", "scope:", "source:", "timestamp:", "extra_key:"]) expect(out).toContain(k);
  });

  test("the exporter tolerates the custom block (the §14 bet): no throw, nothing emitted for it", async () => {
    const o = await doc(`---\ntype: fact\n---\nx\n`);
    const out = await markdown(o, blocks(o).map((b) => b.id));
    expect(out.trim()).toBe("x");
  });

  test("frontmatter: false treats a leading --- block as body, not a header", async () => {
    const o = await doc("---\ntype: fact\n---\nx\n", false);
    expect(frontmatterOf(blocks(o))).toBeNull();
  });

  test("a header-only or empty import still leaves one editable paragraph", async () => {
    const o = await doc("---\ntype: fact\n---\n");
    const bs = blocks(o);
    expect(bs.map((b) => b.type)).toEqual(["frontmatter", "paragraph"]);
  });

  test("diff import updates the header in place, keeping the block id", async () => {
    const o = await doc(`---\ntype: fact\ntitle: old\n---\nx\n`);
    const id = blocks(o)[0]!.id;
    const r = await importMarkdown(o, `---\ntype: fact\ntitle: new\n---\nx\n`, "diff", true);
    expect(blocks(o)[0]!.id).toBe(id);
    expect(frontmatterOf(blocks(o))).toBe("type: fact\ntitle: new");
    expect(r.touched).toEqual([id]);
    expect(r.changed).toBe(0);
  });

  test("a header that differs only in formatting is not a change", async () => {
    const o = await doc(`---\ntype: fact\ntags: [a, b]\n---\nx\n`);
    const r = await importMarkdown(o, `---\ntype: fact\ntags:\n  - a\n  - b\n---\nx\n`, "diff", true);
    expect(r.touched).toEqual([]);
  });
});

const SIX = `---\ntype: fact\n---\n# H\n\nfoo one\n\nfoo two\n\n- bullet\n\n> quote\n\nlast\n`;

describe("diff import", () => {
  test("keeps ids of untouched blocks and replaces only the changed one", async () => {
    const o = await doc(SIX);
    const before = blocks(o).slice(1).map((b) => b.id);
    expect(before).toHaveLength(6);
    const r = await importMarkdown(o, SIX.replace("foo two", "bar two"), "diff", true);
    const after = blocks(o).slice(1).map((b) => b.id);
    expect(after[0]).toBe(before[0]);
    expect(after[1]).toBe(before[1]);
    expect(after[2]).not.toBe(before[2]);
    expect(after.slice(3)).toEqual(before.slice(3));
    expect(r).toMatchObject({ changed: 1, total: 6, touched: [after[2]] });
    expect(await markdown(o)).toContain("bar two");
  });

  test("an unchanged file is a no-op: nothing touched, no update emitted", async () => {
    const o = await doc(SIX);
    let updates = 0;
    o.ydoc.on("update", (_u: Uint8Array, origin: unknown) => {
      if (isOurs(origin)) updates++;
    });
    const r = await importMarkdown(o, SIX, "diff", true);
    expect(r).toMatchObject({ changed: 0, total: 6, touched: [] });
    expect(updates).toBe(0);
  });

  test("inserting a block in the middle keeps every neighbour", async () => {
    const o = await doc(SIX);
    const before = blocks(o).slice(1).map((b) => b.id);
    const r = await importMarkdown(o, SIX.replace("foo two\n", "foo two\n\ninserted\n"), "diff", true);
    const after = blocks(o).slice(1);
    expect(after).toHaveLength(7);
    expect(after.map((b) => b.id).filter((id) => before.includes(id))).toHaveLength(6);
    expect(r.changed).toBe(1);
  });

  test("deleting blocks touches nothing new and counts zero changed", async () => {
    const o = await doc(SIX);
    const r = await importMarkdown(o, SIX.replace("foo one\n\n", "").replace("> quote\n\n", ""), "diff", true);
    expect(blocks(o).slice(1)).toHaveLength(4);
    expect(r).toMatchObject({ changed: 0, total: 4, touched: [] });
  });

  test("rewriting more than half the blocks reports it (the snapshot trigger)", async () => {
    const o = await doc(SIX);
    const r = await importMarkdown(o, `---\ntype: fact\n---\nA\n\nB\n\nC\n\nD\n\n- bullet\n\nlast\n`, "diff", true);
    expect(r.total).toBe(6);
    expect(r.changed).toBe(4);
  });

  test("whitespace-only differences do not replace a block", async () => {
    const o = await doc(SIX);
    const r = await importMarkdown(o, SIX.replace("foo   one", "foo one").replace("foo one", "foo    one"), "diff", true);
    expect(r.changed).toBe(0);
  });

  test("one transaction, one update, carrying the touched ids", async () => {
    const o = await doc(SIX);
    const seen: string[][] = [];
    o.ydoc.on("update", (_u: Uint8Array, origin: unknown) => {
      if (isOurs(origin)) seen.push(origin.touched);
    });
    const r = await importMarkdown(o, SIX.replace("foo one", "x").replace("last", "y"), "diff", true);
    expect(seen).toHaveLength(1);
    expect(seen[0]).toEqual(r.touched);
    expect(r.touched).toHaveLength(2);
  });

  test("a doc with no frontmatter block gains one on a frontmatter import", async () => {
    const o = await doc("x\n", false);
    const r = await importMarkdown(o, "---\ntype: fact\n---\nx\n", "diff", true);
    const bs = blocks(o);
    expect(bs[0]?.type).toBe("frontmatter");
    expect(r.touched).toEqual([bs[0]!.id]);
  });
});

describe("append and replace", () => {
  test("append adds after the existing body and leaves it intact", async () => {
    const o = await doc(SIX);
    const before = blocks(o).map((b) => b.id);
    const r = await importMarkdown(o, "tail\n", "append", false);
    const after = blocks(o);
    expect(after.slice(0, before.length).map((b) => b.id)).toEqual(before);
    expect(after).toHaveLength(before.length + 1);
    expect(r).toMatchObject({ changed: 1, total: 1 });
  });

  test("replace discards every body block but keeps the frontmatter id", async () => {
    const o = await doc(SIX);
    const fm = blocks(o)[0]!.id;
    await importMarkdown(o, "---\ntype: fact\n---\nnew\n", "replace", true);
    const bs = blocks(o);
    expect(bs.map((b) => b.type)).toEqual(["frontmatter", "paragraph"]);
    expect(bs[0]!.id).toBe(fm);
  });
});

describe("yjs mirror", () => {
  test("open from a state, apply an authority update, export the merged text", async () => {
    const a = await doc(SIX);
    const state = Y.encodeStateAsUpdate(a.ydoc);
    const b = open(state);
    expect(await markdown(b)).toBe(await markdown(a));
    // The authority accepts a change on its side and forwards the update.
    let upd: Uint8Array | null = null;
    a.ydoc.on("update", (u: Uint8Array) => {
      upd = u;
    });
    await importMarkdown(a, SIX.replace("last", "final"), "diff", true);
    Y.applyUpdate(b.ydoc, upd!, "authority");
    expect(await markdown(b)).toContain("final");
  });

  test("the fragment name is the shared constant", () => {
    const o = open(new Uint8Array());
    expect(o.ydoc.getXmlFragment(FRAGMENT)).toBe(o.fragment);
  });
});

describe("outline", () => {
  test("§5.1 shape: [fm] line, ids first, tags, nesting, code line count", async () => {
    const o = await doc(`---\ntype: project\ntitle: wth apps\ntags:\n  - wth\n  - openui\n---\n## Decisions\n\n- app = artifact\n  - nested child\n\n\`\`\`rust\npub struct A {}\nfn b() {}\n\`\`\`\n\n| step | crates |\n| --- | --- |\n| 1 | document |\n`);
    const { outline: text, blocks: tree } = outline(o);
    const lines = text.split("\n");
    expect(lines[0]).toBe('[fm] type=project title="wth apps" tags=wth,openui');
    expect(lines[1]).toMatch(/^[0-9a-f-]{36} \[h2\] Decisions$/);
    expect(lines[2]).toMatch(/^[0-9a-f-]{36} • app = artifact$/);
    expect(lines[3]).toMatch(/^ {2}[0-9a-f-]{36} • nested child$/);
    expect(lines[4]).toMatch(/\[code:rust\] pub struct A \{\} … \(2 lines\)$/);
    expect(lines[5]).toMatch(/\[table 2×2\] step \| crates$/);
    expect(tree[2]!.children).toHaveLength(1);
    expect(outline(o, 1).blocks[2]!.children).toHaveLength(0);
  });

  test("long text is truncated to 120 chars", async () => {
    const o = await doc(`${"word ".repeat(60)}\n`, false);
    const line = outline(o).outline.split("\n")[0]!;
    expect(line.endsWith("…")).toBe(true);
    expect(line.length).toBeLessThan(36 + 1 + 122);
  });

  test("image block shows [image] <caption or name> in outline", async () => {
    const o = await doc("![architecture](attachments/abc.png)\n\n![](attachments/def.png)\n", false);
    const lines = outline(o).outline.split("\n");
    expect(lines[0]).toMatch(/^[0-9a-f-]{36} \[image\] architecture$/);
    expect(lines[1]).toMatch(/^[0-9a-f-]{36} \[image\] attachments\/def\.png$/);
  });

  test("file block shows [file] <name> in outline", async () => {
    const o = await doc("[quarterly.pdf](attachments/abc123.pdf)\n\n[attachments/def456.zip](attachments/def456.zip)\n", false);
    const lines = outline(o).outline.split("\n");
    expect(lines[0]).toMatch(/^[0-9a-f-]{36} \[file\] quarterly\.pdf$/);
    expect(lines[1]).toMatch(/^[0-9a-f-]{36} \[file\] attachments\/def456\.zip$/);
  });
});

describe("lcs", () => {
  test("aligns equal keys and skips changed ones", () => {
    expect(lcs(["a", "b", "c", "d"], ["a", "x", "c", "d"])).toEqual([
      [0, 0],
      [2, 2],
      [3, 3],
    ]);
    expect(lcs([], ["a"])).toEqual([]);
    expect(lcs(["a", "a"], ["a"])).toHaveLength(1);
  });
});

/** Strip block ids recursively so before/after block trees can be compared deep-equal. */
function stripIds(bs: DocBlock[]): unknown[] {
  return bs.map((b) => {
    const { id: _id, children, ...rest } = b;
    return { ...rest, children: stripIds(children as DocBlock[]) };
  });
}

/** Build a doc directly from blocks, export via `markdown()`, re-import, and return both trees + md. */
async function roundTripBlocks(initial: PartialDocBlock[]) {
  const o1 = open(new Uint8Array());
  o1.ydoc.transact(() => {
    editor.blocksToYXmlFragment(initial as DocBlock[], o1.fragment);
  }, "test");
  const before = blocks(o1);
  const md = await markdown(o1);
  const o2 = open(new Uint8Array());
  await importMarkdown(o2, md, "replace", false);
  const after = blocks(o2);
  return { before, after, md: md.trim(), o1, o2 };
}

describe("lossless blocks → markdown → blocks round trip", () => {
  test("toggleListItem with children, blank lines, and nested toggles", async () => {
    const { before, after, md } = await roundTripBlocks([
      {
        type: "toggleListItem",
        content: [
          { type: "text", text: "Section ", styles: {} },
          { type: "text", text: "Alpha", styles: { bold: true } },
        ],
        children: [
          { type: "paragraph", content: "First child paragraph" },
          {
            type: "codeBlock",
            props: { language: "ts" },
            content: "const x = 1;\n\nconst y = 2;",
          },
          {
            type: "toggleListItem",
            content: "Nested toggle",
            children: [{ type: "bulletListItem", content: "Leaf bullet" }],
          },
        ],
      },
      { type: "toggleListItem", content: "Empty toggle", children: [] },
    ]);
    expect(md).toContain("<details><summary>Section **Alpha**</summary>");
    expect(md).toContain("<details><summary>Nested toggle</summary>");
    expect(md).toContain("<details><summary>Empty toggle</summary></details>");
    expect(stripIds(after)).toEqual(stripIds(before));
  });

  test("toggleListItem with styling and toggleable heading", async () => {
    const { before, after, md } = await roundTripBlocks([
      {
        type: "toggleListItem",
        props: { textColor: "blue", backgroundColor: "yellow", textAlignment: "center" },
        content: "Styled toggle",
        children: [{ type: "paragraph", content: "Inside" }],
      },
      {
        type: "heading",
        props: { level: 2, isToggleable: true, textColor: "red", backgroundColor: "gray", textAlignment: "right" },
        content: "Toggle heading",
        children: [{ type: "paragraph", content: "Heading child" }],
      },
    ]);
    expect(md).toContain('<details data-text-color="blue" data-background-color="yellow" data-text-alignment="center"><summary>Styled toggle</summary>');
    expect(md).toContain('<details data-text-alignment="right"><summary><h2 data-text-color="red" data-background-color="gray">Toggle heading</h2></summary>');
    expect(stripIds(after)).toEqual(stripIds(before));
  });

  test("toggleListItem works through edit() insert and replace, and <details> in code fence stays code", async () => {
    const o = await doc("intro\n", false);
    const introId = blocks(o)[0]!.id;
    await edit(o, [
      {
        op: "insert",
        after: introId,
        markdown: "<details><summary>Checklist inside</summary>\n\n- [ ] one\n- [x] two\n\n</details>\n\n```html\n<details><summary>literal</summary></details>\n```",
      },
    ]);
    const bs = blocks(o);
    expect(bs.map((b) => b.type)).toEqual(["paragraph", "toggleListItem", "codeBlock"]);
    expect((bs[1]!.children as DocBlock[]).map((c) => c.type)).toEqual(["checkListItem", "checkListItem"]);
    expect((bs[2]!.content as { text: string }[])[0]!.text).toBe("<details><summary>literal</summary></details>");
  });

  test("captioned image, previewWidth, showPreview: false, and image alignment/background", async () => {
    const { before, after, md } = await roundTripBlocks([
      {
        type: "image",
        props: { url: "attachments/a1b2c3d4e5f60708.png", name: "arch", caption: "System diagram" },
      },
      {
        type: "image",
        props: { url: "attachments/1122334455667788.png", name: "sized", previewWidth: 420 },
      },
      {
        type: "image",
        props: { url: "attachments/99aabbccddeeff00.png", name: "collapsed", showPreview: false },
      },
      {
        type: "image",
        props: {
          url: "attachments/deadbeefcafebabe.png",
          name: "full",
          caption: "Full props",
          previewWidth: 320,
          showPreview: false,
          textAlignment: "center",
          backgroundColor: "gray",
        },
      },
    ]);
    expect(md).toContain('<figure><img src="attachments/a1b2c3d4e5f60708.png" alt="arch"><figcaption>System diagram</figcaption></figure>');
    expect(md).toContain('<img src="attachments/1122334455667788.png" alt="sized" width="420">');
    expect(md).toContain('<img src="attachments/99aabbccddeeff00.png" alt="collapsed" data-show-preview="false">');
    expect(md).toContain(
      '<figure data-background-color="gray" data-text-alignment="center"><img src="attachments/deadbeefcafebabe.png" alt="full" width="320" data-show-preview="false"><figcaption>Full props</figcaption></figure>',
    );
    expect(stripIds(after)).toEqual(stripIds(before));
  });

  test("captioned file block, external-URL file block, and colored file block round-trip as single file blocks", async () => {
    const { before, after, md } = await roundTripBlocks([
      {
        type: "file",
        props: { url: "attachments/a1b2c3d4e5f60708.pdf", name: "Q3 Report.pdf", caption: "Final signed copy" },
      },
      {
        type: "file",
        props: { url: "https://example.com/spec.pdf", name: "External Spec" },
      },
      {
        type: "file",
        props: {
          url: "https://example.com/deck.pdf",
          name: "Board Deck",
          caption: "Updated slides",
          backgroundColor: "blue",
        },
      },
    ]);
    expect(md).toContain('<figure><a href="attachments/a1b2c3d4e5f60708.pdf">Q3 Report.pdf</a><figcaption>Final signed copy</figcaption></figure>');
    expect(md).toContain('<figure><a href="https://example.com/spec.pdf">External Spec</a></figure>');
    expect(md).toContain('<figure data-background-color="blue"><a href="https://example.com/deck.pdf">Board Deck</a><figcaption>Updated slides</figcaption></figure>');
    expect(after).toHaveLength(3);
    expect(after.every((b) => b.type === "file")).toBe(true);
    expect(stripIds(after)).toEqual(stripIds(before));
  });

  test("inline underline, textColor, backgroundColor, and combined styles", async () => {
    const { before, after, md } = await roundTripBlocks([
      {
        type: "paragraph",
        content: [
          { type: "text", text: "Plain ", styles: {} },
          { type: "text", text: "underlined", styles: { underline: true } },
          { type: "text", text: " ", styles: {} },
          { type: "text", text: "red", styles: { textColor: "red" } },
          { type: "text", text: " ", styles: {} },
          { type: "text", text: "highlighted", styles: { backgroundColor: "yellow" } },
          { type: "text", text: " ", styles: {} },
          { type: "text", text: "combo", styles: { bold: true, underline: true, textColor: "blue", backgroundColor: "green" } },
        ],
      },
    ]);
    expect(md).toBe(
      'Plain <u>underlined</u> <span data-text-color="red">red</span> <span data-background-color="yellow">highlighted</span> <span data-text-color="blue" data-background-color="green"><u>**combo**</u></span>',
    );
    expect(stripIds(after)).toEqual(stripIds(before));
  });

  test("block textColor, backgroundColor, and textAlignment across block types", async () => {
    const { before, after, md } = await roundTripBlocks([
      {
        type: "paragraph",
        props: { textColor: "red", backgroundColor: "yellow", textAlignment: "center" },
        content: [
          { type: "text", text: "Centered ", styles: {} },
          { type: "text", text: "bold", styles: { bold: true } },
        ],
      },
      {
        type: "heading",
        props: { level: 3, textColor: "purple", textAlignment: "right" },
        content: "Right heading",
      },
      {
        type: "quote",
        props: { textColor: "gray", backgroundColor: "blue" },
        content: "Colored quote",
      },
      {
        type: "bulletListItem",
        props: { textColor: "green", textAlignment: "justify" },
        content: "Styled bullet",
      },
      {
        type: "numberedListItem",
        props: { start: 3, textColor: "orange" },
        content: "Third item",
      },
      {
        type: "checkListItem",
        props: { checked: true, backgroundColor: "yellow", textAlignment: "center" },
        content: "Done task",
      },
    ]);
    expect(md).toContain('<p data-text-color="red" data-background-color="yellow" data-text-alignment="center">Centered <strong>bold</strong></p>');
    expect(md).toContain('<h3 data-text-color="purple" data-text-alignment="right">Right heading</h3>');
    expect(md).toContain('<blockquote data-text-color="gray" data-background-color="blue">Colored quote</blockquote>');
    expect(md).toContain('<ul><li data-text-color="green" data-text-alignment="justify"><p>Styled bullet</p></li></ul>');
    expect(md).toContain('<ol start="3"><li data-text-color="orange"><p>Third item</p></li></ol>');
    expect(md).toContain('<ul><li data-background-color="yellow" data-text-alignment="center"><input type="checkbox" checked><p>Done task</p></li></ul>');
    expect(stripIds(after)).toEqual(stripIds(before));
  });

  test("titled note links and checklists round-trip cleanly", async () => {
    const { before, after, md } = await roundTripBlocks([
      {
        type: "paragraph",
        content: [
          { type: "text", text: "See ", styles: {} },
          { type: "link", href: "theuth://notes/note-42", content: [{ type: "text", text: "Architecture Doc", styles: {} }] },
          { type: "text", text: " and ", styles: {} },
          { type: "link", href: "theuth://notes/note-42#blk-9", content: [{ type: "text", text: "Key Decision", styles: { bold: true } }] },
          { type: "text", text: ".", styles: {} },
        ],
      },
      {
        type: "checkListItem",
        props: { checked: false },
        content: "Open task",
        children: [{ type: "checkListItem", props: { checked: true }, content: "Nested done" }],
      },
    ]);
    expect(md).toContain("See [Architecture Doc](theuth://notes/note-42) and **[Key Decision](theuth://notes/note-42#blk-9)**.");
    expect(md).toContain("- [ ] Open task\n  - [x] Nested done");
    expect(stripIds(after)).toEqual(stripIds(before));
  });

  test("rich tables: headerRows, headerCols, columnWidths, cell colors, alignment, colspan, rowspan", async () => {
    const { before, after, md } = await roundTripBlocks([
      {
        type: "table",
        props: { textColor: "blue" },
        content: {
          type: "tableContent",
          columnWidths: [200, 150],
          headerRows: 1,
          headerCols: 1,
          rows: [
            {
              cells: [
                {
                  type: "tableCell",
                  content: [{ type: "text", text: "Metric", styles: { bold: true } }],
                  props: { colspan: 1, rowspan: 1, backgroundColor: "yellow", textColor: "red", textAlignment: "center" },
                },
                {
                  type: "tableCell",
                  content: [{ type: "text", text: "Value", styles: {} }],
                  props: { colspan: 1, rowspan: 1, backgroundColor: "default", textColor: "default", textAlignment: "right" },
                },
              ],
            },
            {
              cells: [
                {
                  type: "tableCell",
                  content: [{ type: "text", text: "Latency", styles: {} }],
                  props: { colspan: 1, rowspan: 1, backgroundColor: "default", textColor: "default", textAlignment: "left" },
                },
                {
                  type: "tableCell",
                  content: [{ type: "text", text: "12ms", styles: { underline: true } }],
                  props: { colspan: 1, rowspan: 1, backgroundColor: "default", textColor: "default", textAlignment: "right" },
                },
              ],
            },
          ],
        },
      },
      {
        type: "table",
        content: {
          type: "tableContent",
          columnWidths: [100, 120],
          rows: [
            {
              cells: [
                {
                  type: "tableCell",
                  content: [{ type: "text", text: "Merged", styles: {} }],
                  props: { colspan: 2, rowspan: 1, backgroundColor: "default", textColor: "default", textAlignment: "center" },
                },
              ],
            },
            {
              cells: [
                {
                  type: "tableCell",
                  content: [{ type: "text", text: "Tall", styles: {} }],
                  props: { colspan: 1, rowspan: 2, backgroundColor: "default", textColor: "default", textAlignment: "left" },
                },
                {
                  type: "tableCell",
                  content: [{ type: "text", text: "Top", styles: {} }],
                  props: { colspan: 1, rowspan: 1, backgroundColor: "default", textColor: "default", textAlignment: "left" },
                },
              ],
            },
            {
              cells: [
                {
                  type: "tableCell",
                  content: [{ type: "text", text: "Bottom", styles: {} }],
                  props: { colspan: 1, rowspan: 1, backgroundColor: "default", textColor: "default", textAlignment: "left" },
                },
              ],
            },
          ],
        },
      },
    ]);
    expect(md).toContain('<table data-text-color="blue">');
    expect(md).toContain('colwidth="200"');
    expect(md).toContain('colspan="2" colwidth="100,120"');
    expect(md).toContain('rowspan="2"');
    expect(stripIds(after)).toEqual(stripIds(before));
  });

  test("outline tags: [toggle], [ ]/[x], [image], [file], and {styled} hint", async () => {
    const { o1 } = await roundTripBlocks([
      {
        type: "toggleListItem",
        content: "Expandable",
        children: [{ type: "paragraph", content: "Plain child" }],
      },
      { type: "checkListItem", props: { checked: false }, content: "Todo" },
      { type: "checkListItem", props: { checked: true }, content: "Done" },
      { type: "paragraph", content: [{ type: "text", text: "Just ", styles: {} }, { type: "text", text: "bold", styles: { bold: true } }] },
      { type: "paragraph", content: [{ type: "text", text: "Underlined", styles: { underline: true } }] },
      { type: "paragraph", props: { textColor: "red" }, content: "Red block" },
      { type: "paragraph", props: { textAlignment: "center" }, content: "Centered" },
    ]);
    const lines = outline(o1).outline.split("\n");
    expect(lines[0]).toMatch(/^[0-9a-f-]{36} \[toggle\] Expandable$/);
    expect(lines[1]).toMatch(/^ {2}[0-9a-f-]{36} Plain child$/);
    expect(lines[2]).toMatch(/^[0-9a-f-]{36} \[ \] Todo$/);
    expect(lines[3]).toMatch(/^[0-9a-f-]{36} \[x\] Done$/);
    expect(lines[4]).toMatch(/^[0-9a-f-]{36} Just bold$/);
    expect(lines[5]).toMatch(/^[0-9a-f-]{36} Underlined \{styled\}$/);
    expect(lines[6]).toMatch(/^[0-9a-f-]{36} Red block \{styled\}$/);
    expect(lines[7]).toMatch(/^[0-9a-f-]{36} Centered \{styled\}$/);
  });
});

describe("a body with no text", () => {
  test("an image-only body imports as an image block and no text anywhere (the UI must not read that as a failed import)", async () => {
    const o = await doc(`---\n${HEADER}---\n![](attachments/0123456789abcdef.png)\n`);
    const bs = blocks(o);
    expect(bs.map((b) => b.type)).toEqual(["frontmatter", "image"]);
    expect(o.fragment.toString().replace(/<[^>]*>/g, "").trim()).toBe("");
  });
});
