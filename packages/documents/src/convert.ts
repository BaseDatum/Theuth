/**
 * Markdown ⇄ blocks ⇄ Y.XmlFragment, on top of BlockNote's headless editor (design 59 §3.2,
 * §4.3–§4.5, §5.1). Pure of I/O: `inproc.ts` owns the wire, this owns the conversions and the
 * one-transaction import. Everything here is exercised by `test/*.test.ts` without a runtime host.
 */
import { filenameFromURL } from "@blocknote/core";
import { ServerBlockNoteEditor } from "./inproc/editor.ts";
import * as Y from "yjs";
import type { Anchor, Edit, EditError, EditResult, ImportMode, ImportResult, OutlineBlock, Restore } from "./protocol.ts";
import { type DocBlock, type DocumentSchema, FRAGMENT, isRelativeAttachmentHref, links, schema } from "./schema.ts";
import { emitHeader, get, parseHeader, splitFrontmatter } from "./yaml.ts";

/** Transaction origin of every change this module makes; the helper forwards only these (§3.2 `ev: update`). */
export type Origin = { helper: true; touched: string[]; changed?: number; total?: number };
export const isOurs = (origin: unknown): origin is Origin =>
  typeof origin === "object" && origin !== null && "helper" in origin && origin.helper === true;

/** The one headless editor: schema-aware conversions, no view, no persistence. */
export const editor = ServerBlockNoteEditor.create({ schema, links });

type Editor = ServerBlockNoteEditor<
  DocumentSchema["blockSchema"],
  DocumentSchema["inlineContentSchema"],
  DocumentSchema["styleSchema"]
>;
const ed = editor as Editor;

/** One open document mirrored from the authority. */
export type Open = { ydoc: Y.Doc; fragment: Y.XmlFragment };

export function open(state: Uint8Array, fragment = FRAGMENT): Open {
  const ydoc = new Y.Doc();
  if (state.length > 0) Y.applyUpdate(ydoc, state, "authority");
  return { ydoc, fragment: ydoc.getXmlFragment(fragment) };
}

/** Current top-level blocks; an empty fragment is an empty document. */
export function blocks(o: Open): DocBlock[] {
  if (o.fragment.length === 0) return [];
  return ed.yXmlFragmentToBlocks(o.fragment);
}

type FmBlock = Extract<DocBlock, { type: "frontmatter" }>;
const isFrontmatter = (b: DocBlock): b is FmBlock => b.type === "frontmatter";

/** The frontmatter block's YAML header body, when the document has one. */
export function frontmatterOf(bs: DocBlock[]): string | null {
  const fm = bs[0];
  return fm && isFrontmatter(fm) ? fm.props.yaml : null;
}

/**
 * Canonical markdown of the document (or of `only` these block ids, any depth, in document order).
 * Emits clean CommonMark/GFM for plain blocks and minimal BlockNote-compatible HTML only for
 * features plain Markdown cannot carry (toggles, underline, colours, alignment, image width/preview,
 * captioned/external files, rich tables) so `markdown → importMarkdown` round-trips losslessly.
 * A leading frontmatter block becomes the `---` YAML header (§4.5). `annotate` (§5.1
 * `doc_read(format="markdown")`) prefixes each block with `<!-- <id> -->`, or `<!-- <id> by <name> -->`
 * when `authors` names it (§11 member-authored text).
 */
export async function markdown(o: Open, only?: string[], annotate = false, authors: Record<string, string> = {}): Promise<string> {
  const bs = blocks(o);
  const yaml = frontmatterOf(bs);
  let body = yaml === null ? bs : bs.slice(1);
  if (only) {
    const wanted: Record<string, true> = Object.fromEntries(only.map((id) => [id, true]));
    body = flatten(body).filter((b) => wanted[b.id]);
  }
  let md: string;
  if (body.length === 0) md = "";
  else if (!annotate) md = blocksToMarkdown(body);
  else {
    const parts = body.map((b) => {
      const by = authors[b.id];
      return `<!-- ${b.id}${by ? ` by ${by}` : ""} -->\n${blocksToMarkdown([b]).trimEnd()}\n`;
    });
    md = parts.join("\n");
  }
  if (only || yaml === null) return md;
  return `---\n${yaml.endsWith("\n") || yaml === "" ? yaml : `${yaml}\n`}---\n${md}`;
}

// --- Lossless block-tree → markdown serializer ---

type InlineStyles = {
  bold?: boolean;
  italic?: boolean;
  strike?: boolean;
  code?: boolean;
  underline?: boolean;
  textColor?: string;
  backgroundColor?: string;
};

type TextNode = { type: "text"; text: string; styles?: InlineStyles };
type LinkNode = { type: "link"; href: string; content: TextNode[] };
type InlineNode = TextNode | LinkNode;

type TableCellNorm = {
  content: InlineNode[];
  colspan: number;
  rowspan: number;
  backgroundColor: string;
  textColor: string;
  textAlignment: string;
};

type TableContentShape = {
  type: "tableContent";
  columnWidths?: (number | null | undefined)[];
  headerRows?: number;
  headerCols?: number;
  rows: { cells: unknown[] }[];
};

function escHtml(s: string): string {
  return s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
}

function escAttr(s: string): string {
  return escHtml(s).replace(/"/g, "&quot;");
}

function escMdHref(href: string): string {
  return href.replace(/[\\()]/g, "\\$&");
}

function inlineColorAttrs(styles: InlineStyles): string {
  const attrs: string[] = [];
  if (styles.textColor && styles.textColor !== "default") {
    attrs.push(`data-text-color="${escAttr(styles.textColor)}"`);
  }
  if (styles.backgroundColor && styles.backgroundColor !== "default") {
    attrs.push(`data-background-color="${escAttr(styles.backgroundColor)}"`);
  }
  return attrs.join(" ");
}

function wrapMdDelimiter(text: string, delim: string): string {
  const m = text.match(/^(\s*)([\s\S]*?)(\s*)$/);
  if (!m || !m[2]) return text;
  return `${m[1]}${delim}${m[2]}${delim}${m[3]}`;
}

function formatCodeSpan(text: string): string {
  const maxRun = Math.max(0, ...(text.match(/`+/g) ?? []).map((s) => s.length));
  const fence = "`".repeat(maxRun + 1);
  const pad = text.startsWith("`") || text.endsWith("`") || (text.startsWith(" ") && text.endsWith(" ") && /\S/.test(text));
  return `${fence}${pad ? ` ${text} ` : text}${fence}`;
}

function serializeTextMd(node: TextNode, inTableCell = false): string {
  const styles = node.styles ?? {};
  let raw = node.text;
  if (raw === "") return "";
  let out: string;
  if (styles.code) {
    out = formatCodeSpan(inTableCell ? raw.replace(/\n/g, " ") : raw);
  } else {
    out = inTableCell ? raw.replace(/\n/g, "<br>") : raw.replace(/\n/g, "\\\n");
    if (styles.bold && styles.italic) out = wrapMdDelimiter(out, "***");
    else if (styles.bold) out = wrapMdDelimiter(out, "**");
    else if (styles.italic) out = wrapMdDelimiter(out, "*");
    if (styles.strike) out = wrapMdDelimiter(out, "~~");
  }
  if (styles.code) {
    if (styles.bold && styles.italic) out = `***${out}***`;
    else if (styles.bold) out = `**${out}**`;
    else if (styles.italic) out = `*${out}*`;
    if (styles.strike) out = `~~${out}~~`;
  }
  if (styles.underline) out = `<u>${out}</u>`;
  const colorAttrs = inlineColorAttrs(styles);
  if (colorAttrs) out = `<span ${colorAttrs}>${out}</span>`;
  return out;
}

function sharedLinkStyles(nodes: TextNode[]): InlineStyles {
  const nonEmpty = nodes.filter((n) => n.text.length > 0);
  if (nonEmpty.length === 0) return {};
  const first = nonEmpty[0]!.styles ?? {};
  const shared: InlineStyles = {};
  if (first.bold && nonEmpty.every((n) => n.styles?.bold)) shared.bold = true;
  if (first.italic && nonEmpty.every((n) => n.styles?.italic)) shared.italic = true;
  if (first.strike && nonEmpty.every((n) => n.styles?.strike)) shared.strike = true;
  if (first.underline && nonEmpty.every((n) => n.styles?.underline)) shared.underline = true;
  if (first.textColor && first.textColor !== "default" && nonEmpty.every((n) => n.styles?.textColor === first.textColor)) {
    shared.textColor = first.textColor;
  }
  if (
    first.backgroundColor &&
    first.backgroundColor !== "default" &&
    nonEmpty.every((n) => n.styles?.backgroundColor === first.backgroundColor)
  ) {
    shared.backgroundColor = first.backgroundColor;
  }
  return shared;
}

function wrapStyledMd(out: string, styles: InlineStyles): string {
  let res = out;
  if (styles.bold && styles.italic) res = `***${res}***`;
  else if (styles.bold) res = `**${res}**`;
  else if (styles.italic) res = `*${res}*`;
  if (styles.strike) res = `~~${res}~~`;
  if (styles.underline) res = `<u>${res}</u>`;
  const colorAttrs = inlineColorAttrs(styles);
  if (colorAttrs) res = `<span ${colorAttrs}>${res}</span>`;
  return res;
}

function serializeInlineMd(content: unknown, inTableCell = false): string {
  if (!Array.isArray(content)) return "";
  let out = "";
  for (const raw of content as InlineNode[]) {
    if (!raw || typeof raw !== "object") continue;
    if (raw.type === "text") {
      out += serializeTextMd(raw, inTableCell);
    } else if (raw.type === "link") {
      const hoisted = sharedLinkStyles(raw.content);
      const stripped = raw.content.map((t) => {
        if (!t.styles) return t;
        const next: InlineStyles = { ...t.styles };
        if (hoisted.bold) delete next.bold;
        if (hoisted.italic) delete next.italic;
        if (hoisted.strike) delete next.strike;
        if (hoisted.underline) delete next.underline;
        if (hoisted.textColor) delete next.textColor;
        if (hoisted.backgroundColor) delete next.backgroundColor;
        return { ...t, styles: next };
      });
      const inner = serializeInlineMd(stripped, inTableCell);
      out += wrapStyledMd(`[${inner}](${escMdHref(raw.href)})`, hoisted);
    }
  }
  return out;
}

function serializeTextHtml(node: TextNode): string {
  const styles = node.styles ?? {};
  if (node.text === "") return "";
  let out = escHtml(node.text).replace(/\n/g, "<br>");
  if (styles.code) out = `<code>${out}</code>`;
  if (styles.bold) out = `<strong>${out}</strong>`;
  if (styles.italic) out = `<em>${out}</em>`;
  if (styles.strike) out = `<s>${out}</s>`;
  if (styles.underline) out = `<u>${out}</u>`;
  const colorAttrs = inlineColorAttrs(styles);
  if (colorAttrs) out = `<span ${colorAttrs}>${out}</span>`;
  return out;
}

function serializeInlineHtml(content: unknown): string {
  if (!Array.isArray(content)) return "";
  let out = "";
  for (const raw of content as InlineNode[]) {
    if (!raw || typeof raw !== "object") continue;
    if (raw.type === "text") {
      out += serializeTextHtml(raw);
    } else if (raw.type === "link") {
      const inner = serializeInlineHtml(raw.content);
      out += `<a href="${escAttr(raw.href)}">${inner}</a>`;
    }
  }
  return out;
}

function blockStyleAttrs(props: Record<string, unknown>, includeAlignment = true): string {
  const attrs: string[] = [];
  const tc = typeof props.textColor === "string" ? props.textColor : "";
  const bg = typeof props.backgroundColor === "string" ? props.backgroundColor : "";
  const al = includeAlignment && typeof props.textAlignment === "string" ? props.textAlignment : "";
  if (tc && tc !== "default") attrs.push(`data-text-color="${escAttr(tc)}"`);
  if (bg && bg !== "default") attrs.push(`data-background-color="${escAttr(bg)}"`);
  if (al && al !== "left") attrs.push(`data-text-alignment="${escAttr(al)}"`);
  return attrs.length > 0 ? ` ${attrs.join(" ")}` : "";
}

function hasBlockStyle(props: Record<string, unknown>, includeAlignment = true): boolean {
  return blockStyleAttrs(props, includeAlignment) !== "";
}

function isUnorderedListType(t: string): boolean {
  return t === "bulletListItem" || t === "checkListItem";
}

function listTreeNeedsHtml(list: DocBlock[]): boolean {
  for (const b of list) {
    if (hasBlockStyle(b.props as Record<string, unknown>)) return true;
    const kids = b.children as DocBlock[];
    if (kids.length > 0) {
      for (const k of kids) {
        if (k.type !== "bulletListItem" && k.type !== "checkListItem" && k.type !== "numberedListItem") {
          return true;
        }
      }
      if (listTreeNeedsHtml(kids)) return true;
    }
  }
  return false;
}

function serializeBlockHtml(b: DocBlock): string {
  const props = b.props as Record<string, unknown>;
  const kids = b.children as DocBlock[];
  switch (b.type) {
    case "frontmatter":
      return "";
    case "paragraph":
      return `<p${blockStyleAttrs(props)}>${serializeInlineHtml(b.content)}</p>`;
    case "heading": {
      const level = Number(props.level ?? 1);
      if (props.isToggleable) {
        const alignAttr = props.textAlignment && props.textAlignment !== "left" ? ` data-text-alignment="${escAttr(String(props.textAlignment))}"` : "";
        const colorAttrs = blockStyleAttrs(props, false);
        const childHtml = kids.length > 0 ? serializeBlocksHtml(kids) : "";
        return `<details${alignAttr}><summary><h${level}${colorAttrs}>${serializeInlineHtml(b.content)}</h${level}></summary>${childHtml}</details>`;
      }
      return `<h${level}${blockStyleAttrs(props)}>${serializeInlineHtml(b.content)}</h${level}>`;
    }
    case "toggleListItem": {
      const childHtml = kids.length > 0 ? serializeBlocksHtml(kids) : "";
      return `<details${blockStyleAttrs(props)}><summary>${serializeInlineHtml(b.content)}</summary>${childHtml}</details>`;
    }
    case "quote":
      return `<blockquote${blockStyleAttrs(props, false)}>${serializeInlineHtml(b.content)}</blockquote>`;
    case "divider":
      return "<hr>";
    case "codeBlock": {
      const lang = typeof props.language === "string" && props.language ? ` data-language="${escAttr(props.language)}"` : "";
      return `<pre><code${lang}>${escHtml(textOf(b))}</code></pre>`;
    }
    case "image":
      return serializeImageHtml(b);
    case "file":
      return serializeFileHtml(b);
    case "table":
      return serializeTableHtml(b);
    case "bulletListItem":
    case "checkListItem":
    case "numberedListItem":
      return serializeListRunHtml([b]);
    default:
      return "";
  }
}

function serializeBlocksHtml(bs: DocBlock[]): string {
  let out = "";
  let i = 0;
  while (i < bs.length) {
    const b = bs[i]!;
    if (isUnorderedListType(b.type)) {
      const run: DocBlock[] = [];
      while (i < bs.length && isUnorderedListType(bs[i]!.type)) run.push(bs[i++]!);
      out += serializeListRunHtml(run);
      continue;
    }
    if (b.type === "numberedListItem") {
      const run: DocBlock[] = [];
      while (i < bs.length && bs[i]!.type === "numberedListItem") run.push(bs[i++]!);
      out += serializeListRunHtml(run);
      continue;
    }
    out += serializeBlockHtml(b);
    i++;
  }
  return out;
}

function serializeListRunHtml(run: DocBlock[]): string {
  const first = run[0]!;
  const isOrdered = first.type === "numberedListItem";
  const start = isOrdered ? (first.props as { start?: number }).start : undefined;
  const tag = isOrdered ? "ol" : "ul";
  const startAttr = start !== undefined && start !== 1 ? ` start="${start}"` : "";
  const items = run.map((b) => {
    const attrs = blockStyleAttrs(b.props as Record<string, unknown>);
    const cb = b.type === "checkListItem" ? `<input type="checkbox"${(b.props as { checked?: boolean }).checked ? " checked" : ""}>` : "";
    const kids = b.children as DocBlock[];
    const childHtml = kids.length > 0 ? serializeBlocksHtml(kids) : "";
    return `<li${attrs}>${cb}<p>${serializeInlineHtml(b.content)}</p>${childHtml}</li>`;
  });
  return `<${tag}${startAttr}>${items.join("")}</${tag}>`;
}

function serializeImageHtml(b: Extract<DocBlock, { type: "image" }>): string {
  const { url, name, caption, showPreview, previewWidth, textAlignment, backgroundColor } = b.props;
  const imgAttrs: string[] = [`src="${escAttr(url)}"`];
  if (name) imgAttrs.push(`alt="${escAttr(name)}"`);
  if (typeof previewWidth === "number" && previewWidth > 0) imgAttrs.push(`width="${previewWidth}"`);
  if (showPreview === false) imgAttrs.push(`data-show-preview="false"`);
  const styleAttrs = blockStyleAttrs({ textAlignment, backgroundColor }, true);
  if (caption) {
    return `<figure${styleAttrs}><img ${imgAttrs.join(" ")}><figcaption>${escHtml(caption)}</figcaption></figure>`;
  }
  return `<img ${imgAttrs.join(" ")}${styleAttrs}>`;
}

function serializeFileHtml(b: Extract<DocBlock, { type: "file" }>): string {
  const { url, name, caption, backgroundColor } = b.props;
  if (!url) return "<embed>";
  const label = name || filenameFromURL(url) || url;
  const bgAttr = backgroundColor && backgroundColor !== "default" ? ` data-background-color="${escAttr(backgroundColor)}"` : "";
  const capHtml = caption ? `<figcaption>${escHtml(caption)}</figcaption>` : "";
  return `<figure${bgAttr}><a href="${escAttr(url)}">${escHtml(label)}</a>${capHtml}</figure>`;
}

function normalizeTableCell(cell: unknown): TableCellNorm {
  if (cell && typeof cell === "object" && "type" in cell && (cell as { type?: string }).type === "tableCell") {
    const c = cell as { content?: InlineNode[]; props?: Record<string, unknown> };
    const p = c.props ?? {};
    return {
      content: Array.isArray(c.content) ? c.content : [],
      colspan: typeof p.colspan === "number" && p.colspan > 1 ? p.colspan : 1,
      rowspan: typeof p.rowspan === "number" && p.rowspan > 1 ? p.rowspan : 1,
      backgroundColor: typeof p.backgroundColor === "string" && p.backgroundColor ? p.backgroundColor : "default",
      textColor: typeof p.textColor === "string" && p.textColor ? p.textColor : "default",
      textAlignment: typeof p.textAlignment === "string" && p.textAlignment ? p.textAlignment : "left",
    };
  }
  return {
    content: Array.isArray(cell) ? (cell as InlineNode[]) : [],
    colspan: 1,
    rowspan: 1,
    backgroundColor: "default",
    textColor: "default",
    textAlignment: "left",
  };
}

function canEmitGfmTable(b: Extract<DocBlock, { type: "table" }>, tc: TableContentShape, rows: TableCellNorm[][]): boolean {
  if (b.props.textColor && b.props.textColor !== "default") return false;
  if ((tc.headerRows ?? 0) !== 1) return false;
  if ((tc.headerCols ?? 0) !== 0) return false;
  if ((tc.columnWidths ?? []).some((w) => typeof w === "number" && w > 0)) return false;
  if (rows.length === 0 || rows[0]!.length === 0) return false;
  const colCount = rows[0]!.length;
  // BlockNote's GFM parser drops <thead> if every header cell is blank.
  const allHeaderBlank = rows[0]!.every((c) => serializeInlineMd(c.content, true).trim() === "");
  if (allHeaderBlank) return false;
  for (const row of rows) {
    if (row.length !== colCount) return false;
    for (const c of row) {
      if (c.colspan !== 1 || c.rowspan !== 1) return false;
      if (c.backgroundColor !== "default" || c.textColor !== "default" || c.textAlignment !== "left") return false;
    }
  }
  return true;
}

function serializeTableGfm(rows: TableCellNorm[][]): string {
  const cols = rows[0]!.length;
  const grid = rows.map((r) => r.map((c) => serializeInlineMd(c.content, true).trim().replace(/\|/g, "\\|")));
  const widths: number[] = [];
  for (let c = 0; c < cols; c++) {
    let w = 3;
    for (const r of grid) w = Math.max(w, r[c]?.length ?? 0);
    widths.push(w);
  }
  const fmtRow = (r: string[]) => `| ${r.map((cell, i) => cell.padEnd(widths[i]!)).join(" | ")} |`;
  const sep = `| ${widths.map((w) => "-".repeat(w)).join(" | ")} |`;
  return [fmtRow(grid[0]!), sep, ...grid.slice(1).map(fmtRow)].join("\n");
}

function serializeTableHtml(b: Extract<DocBlock, { type: "table" }>): string {
  const tc = b.content as unknown as TableContentShape;
  const rows = tc.rows.map((r) => r.cells.map(normalizeTableCell));
  const headerRows = tc.headerRows ?? 0;
  const headerCols = tc.headerCols ?? 0;
  const colWidths = tc.columnWidths ?? [];
  const tableAttr = b.props.textColor && b.props.textColor !== "default" ? ` data-text-color="${escAttr(b.props.textColor)}"` : "";

  // Track occupied (row, col) grid slots so colIdx and colwidth match spanned cells.
  const occupied: boolean[][] = [];
  const rowHtmls: string[] = [];
  for (let r = 0; r < rows.length; r++) {
    occupied[r] ??= [];
    let colIdx = 0;
    const cellHtmls: string[] = [];
    for (const cell of rows[r]!) {
      while (occupied[r]![colIdx]) colIdx++;
      for (let dr = 0; dr < cell.rowspan; dr++) {
        occupied[r + dr] ??= [];
        for (let dc = 0; dc < cell.colspan; dc++) occupied[r + dr]![colIdx + dc] = true;
      }
      const isHeader = r < headerRows || colIdx < headerCols;
      const tag = isHeader ? "th" : "td";
      const attrs: string[] = [];
      if (cell.colspan > 1) attrs.push(`colspan="${cell.colspan}"`);
      if (cell.rowspan > 1) attrs.push(`rowspan="${cell.rowspan}"`);
      const spanWidths = Array.from({ length: cell.colspan }, (_, k) => colWidths[colIdx + k]);
      if (spanWidths.some((w) => typeof w === "number" && w > 0)) {
        attrs.push(`colwidth="${spanWidths.map((w) => (typeof w === "number" && w > 0 ? w : 0)).join(",")}"`);
      }
      const styleA = blockStyleAttrs(cell, true);
      const attrStr = (attrs.length > 0 ? ` ${attrs.join(" ")}` : "") + styleA;
      cellHtmls.push(`<${tag}${attrStr}>${serializeInlineHtml(cell.content)}</${tag}>`);
      colIdx += cell.colspan;
    }
    rowHtmls.push(`<tr>${cellHtmls.join("")}</tr>`);
  }

  const head = headerRows > 0 ? `<thead>\n${rowHtmls.slice(0, headerRows).join("\n")}\n</thead>\n` : "";
  const bodyRows = rowHtmls.slice(headerRows);
  const body = bodyRows.length > 0 ? `<tbody>\n${bodyRows.join("\n")}\n</tbody>\n` : "";
  return `<table${tableAttr}>\n${head}${body}</table>`;
}

function serializeListItemMd(b: DocBlock, marker: string, indent: string, childIndentStep = marker.length): string {
  const line = `${indent}${marker}${serializeInlineMd(b.content)}`;
  const kids = b.children as DocBlock[];
  if (kids.length === 0) return line;
  const childIndent = `${indent}${" ".repeat(childIndentStep)}`;
  return `${line}\n${serializeListItemsMd(kids, childIndent)}`;
}

function serializeListItemsMd(items: DocBlock[], indent: string): string {
  const lines: string[] = [];
  let num = 1;
  for (let i = 0; i < items.length; i++) {
    const b = items[i]!;
    if (b.type === "bulletListItem") {
      num = 1;
      lines.push(serializeListItemMd(b, "* ", indent, 2));
    } else if (b.type === "checkListItem") {
      num = 1;
      lines.push(serializeListItemMd(b, b.props.checked ? "- [x] " : "- [ ] ", indent, 2));
    } else if (b.type === "numberedListItem") {
      if (i === 0 || items[i - 1]!.type !== "numberedListItem") {
        num = b.props.start ?? 1;
      }
      lines.push(serializeListItemMd(b, `${num}. `, indent));
      num++;
    }
  }
  return lines.join("\n");
}

function serializeCodeBlock(b: Extract<DocBlock, { type: "codeBlock" }>): string {
  const code = textOf(b);
  const lang = b.props.language || "";
  const maxRun = Math.max(0, ...(code.match(/`+/g) ?? []).map((s) => s.length));
  const fence = "`".repeat(Math.max(3, maxRun + 1));
  if (!code) return `${fence}${lang}\n${fence}`;
  const trimmed = code.endsWith("\n") ? code.slice(0, -1) : code;
  return `${fence}${lang}\n${trimmed}\n${fence}`;
}

/** Serialize body blocks to canonical lossless markdown (no frontmatter handling). */
export function blocksToMarkdown(bs: DocBlock[]): string {
  const chunks: string[] = [];
  let i = 0;
  while (i < bs.length) {
    const b = bs[i]!;
    if (isFrontmatter(b)) {
      i++;
      continue;
    }
    if (isUnorderedListType(b.type)) {
      const run: DocBlock[] = [];
      while (i < bs.length && isUnorderedListType(bs[i]!.type)) run.push(bs[i++]!);
      chunks.push(listTreeNeedsHtml(run) ? serializeListRunHtml(run) : serializeListItemsMd(run, ""));
      continue;
    }
    if (b.type === "numberedListItem") {
      const run: DocBlock[] = [];
      while (i < bs.length && bs[i]!.type === "numberedListItem") run.push(bs[i++]!);
      chunks.push(listTreeNeedsHtml(run) ? serializeListRunHtml(run) : serializeListItemsMd(run, ""));
      continue;
    }
    i++;
    const props = b.props as Record<string, unknown>;
    const kids = b.children as DocBlock[];
    let chunk = "";
    switch (b.type) {
      case "paragraph": {
        if (hasBlockStyle(props)) {
          chunk = `<p${blockStyleAttrs(props)}>${serializeInlineHtml(b.content)}</p>`;
        } else {
          chunk = serializeInlineMd(b.content);
        }
        if (kids.length > 0) {
          const childMd = blocksToMarkdown(kids).trimEnd();
          if (childMd) chunk = chunk ? `${chunk}\n\n${childMd}` : childMd;
        }
        break;
      }
      case "heading": {
        const level = Number(props.level ?? 1);
        if (props.isToggleable) {
          const alignAttr = props.textAlignment && props.textAlignment !== "left" ? ` data-text-alignment="${escAttr(String(props.textAlignment))}"` : "";
          const colorAttrs = blockStyleAttrs(props, false);
          const head = `<details${alignAttr}><summary><h${level}${colorAttrs}>${serializeInlineHtml(b.content)}</h${level}></summary>`;
          const childMd = kids.length > 0 ? blocksToMarkdown(kids).trimEnd() : "";
          chunk = childMd ? `${head}\n\n${childMd}\n\n</details>` : `${head}</details>`;
        } else if (hasBlockStyle(props)) {
          chunk = `<h${level}${blockStyleAttrs(props)}>${serializeInlineHtml(b.content)}</h${level}>`;
        } else {
          chunk = `${"#".repeat(level)} ${serializeInlineMd(b.content)}`;
        }
        if (!props.isToggleable && kids.length > 0) {
          const childMd = blocksToMarkdown(kids).trimEnd();
          if (childMd) chunk = `${chunk}\n\n${childMd}`;
        }
        break;
      }
      case "toggleListItem": {
        const head = `<details${blockStyleAttrs(props)}><summary>${serializeInlineMd(b.content)}</summary>`;
        const childMd = kids.length > 0 ? blocksToMarkdown(kids).trimEnd() : "";
        chunk = childMd ? `${head}\n\n${childMd}\n\n</details>` : `${head}</details>`;
        break;
      }
      case "quote": {
        if (hasBlockStyle(props, false)) {
          chunk = `<blockquote${blockStyleAttrs(props, false)}>${serializeInlineHtml(b.content)}</blockquote>`;
        } else {
          chunk = serializeInlineMd(b.content)
            .split("\n")
            .map((line) => `> ${line}`)
            .join("\n");
        }
        if (kids.length > 0) {
          const childMd = blocksToMarkdown(kids).trimEnd();
          if (childMd) chunk = `${chunk}\n\n${childMd}`;
        }
        break;
      }
      case "codeBlock": {
        chunk = serializeCodeBlock(b);
        break;
      }
      case "divider": {
        chunk = "---";
        break;
      }
      case "image": {
        const { url, name, caption, showPreview, previewWidth, textAlignment, backgroundColor } = b.props;
        const needsHtml =
          !url ||
          Boolean(caption) ||
          (typeof previewWidth === "number" && previewWidth > 0) ||
          showPreview === false ||
          (textAlignment && textAlignment !== "left") ||
          (backgroundColor && backgroundColor !== "default");
        chunk = needsHtml ? serializeImageHtml(b) : `![${name}](${escMdHref(url)})`;
        break;
      }
      case "file": {
        const { url, name, caption, backgroundColor } = b.props;
        if (!url) {
          chunk = "<embed>";
        } else {
          const label = name || filenameFromURL(url) || url;
          const needsHtml =
            Boolean(caption) ||
            !isRelativeAttachmentHref(url) ||
            (backgroundColor && backgroundColor !== "default");
          chunk = needsHtml ? serializeFileHtml(b) : `[${label}](${escMdHref(url)})`;
        }
        break;
      }
      case "table": {
        const tc = b.content as unknown as TableContentShape;
        const rows = tc.rows.map((r) => r.cells.map(normalizeTableCell));
        chunk = canEmitGfmTable(b, tc, rows) ? serializeTableGfm(rows) : serializeTableHtml(b);
        break;
      }
      default: {
        chunk = serializeInlineMd(b.content);
        break;
      }
    }
    if (chunk !== "") chunks.push(chunk);
  }
  return chunks.length === 0 ? "" : `${chunks.join("\n\n")}\n`;
}

/** Pre-order walk of a block tree (outline order). */
export function flatten(bs: DocBlock[]): DocBlock[] {
  const out: DocBlock[] = [];
  const walk = (list: DocBlock[]) => {
    for (const b of list) {
      out.push(b);
      if (b.children.length > 0) walk(b.children as DocBlock[]);
    }
  };
  walk(bs);
  return out;
}

/** Where `id` lives: the array holding it (top level or a parent's children), its index, and that parent. */
type Located = { list: DocBlock[]; index: number; parent: DocBlock | null };

function locate(bs: DocBlock[], id: string, parent: DocBlock | null = null): Located | null {
  const i = bs.findIndex((b) => b.id === id);
  if (i !== -1) return { list: bs, index: i, parent };
  for (const b of bs) {
    if (b.children.length > 0) {
      const hit = locate(b.children as DocBlock[], id, b);
      if (hit) return hit;
    }
  }
  return null;
}

/** The ids around the best prefix match of `id`, ±3 in outline order (§5.2 "nearest ids"). */
export function nearest(bs: DocBlock[], id: string, radius = 3): string[] {
  const ids = flatten(bs).map((b) => b.id);
  if (ids.length === 0) return [];
  let best = 0;
  let bestLen = -1;
  ids.forEach((candidate, i) => {
    let n = 0;
    while (n < id.length && n < candidate.length && id[n] === candidate[n]) n++;
    if (n > bestLen) {
      bestLen = n;
      best = i;
    }
  });
  return ids.slice(Math.max(0, best - radius), best + radius + 1);
}

export class EditFailure extends Error {
  constructor(readonly detail: EditError) {
    super(JSON.stringify(detail));
  }
}

const fail = (detail: EditError): never => {
  throw new EditFailure(detail);
};

type MdSegment =
  | { kind: "md"; text: string }
  | { kind: "details"; openTag: string; summary: string; body: string };

function parseDetailsInner(openTag: string, inner: string): Extract<MdSegment, { kind: "details" }> {
  const m = inner.match(/^\s*<summary(?:\s[^>]*)?>([\s\S]*?)<\/summary>([\s\S]*)$/i);
  if (m) return { kind: "details", openTag, summary: m[1]!, body: m[2]! };
  return { kind: "details", openTag, summary: "", body: inner };
}

/**
 * Split top-level `<details>...</details>` blocks out of markdown while respecting fenced code blocks
 * and nested `<details>` tags, so blank lines and arbitrary markdown children inside toggles parse
 * recursively instead of being truncated by BlockNote's raw-HTML blank-line boundary.
 */
function splitDetailsSegments(md: string): MdSegment[] {
  const lines = md.split("\n");
  const segments: MdSegment[] = [];
  let mdBuf: string[] = [];
  let fenceChar = "";
  let fenceLen = 0;

  const flushMd = () => {
    if (mdBuf.length > 0) {
      segments.push({ kind: "md", text: mdBuf.join("\n") });
      mdBuf = [];
    }
  };

  const updateFence = (line: string): boolean => {
    const m = line.match(/^ {0,3}(`{3,}|~{3,})/);
    if (!m) return false;
    const ch = m[1]![0]!;
    const len = m[1]!.length;
    if (!fenceChar) {
      fenceChar = ch;
      fenceLen = len;
      return true;
    }
    if (ch === fenceChar && len >= fenceLen && new RegExp(`^ {0,3}${ch}{${fenceLen},}\\s*$`).test(line)) {
      fenceChar = "";
      fenceLen = 0;
      return true;
    }
    return false;
  };

  let i = 0;
  while (i < lines.length) {
    const line = lines[i]!;
    if (fenceChar) {
      updateFence(line);
      mdBuf.push(line);
      i++;
      continue;
    }
    if (updateFence(line)) {
      mdBuf.push(line);
      i++;
      continue;
    }
    const openMatch = line.match(/^\s*(<details(?:\s[^>]*)?>)([\s\S]*)$/i);
    if (!openMatch) {
      mdBuf.push(line);
      i++;
      continue;
    }
    const openTag = openMatch[1]!;
    const collected: string[] = [openMatch[2]!];
    let depth = 1;
    let innerFenceChar = "";
    let innerFenceLen = 0;
    const scanLine = (text: string): number => {
      const re = /<(\/)?details(?:\s[^>]*)?>/gi;
      let match: RegExpExecArray | null;
      while ((match = re.exec(text)) !== null) {
        if (match[1]) {
          depth--;
          if (depth === 0) return match.index;
        } else {
          depth++;
        }
      }
      return -1;
    };

    const closeOnFirst = scanLine(openMatch[2]!);
    if (closeOnFirst !== -1) {
      flushMd();
      const inner = openMatch[2]!.slice(0, closeOnFirst);
      const after = openMatch[2]!.slice(closeOnFirst).replace(/^<\/details>/i, "");
      segments.push(parseDetailsInner(openTag, inner));
      if (after.trim()) mdBuf.push(after);
      i++;
      continue;
    }

    let j = i + 1;
    let foundClose = false;
    while (j < lines.length) {
      const l = lines[j]!;
      const fm = l.match(/^ {0,3}(`{3,}|~{3,})/);
      if (fm) {
        const ch = fm[1]![0]!;
        const len = fm[1]!.length;
        if (!innerFenceChar) {
          innerFenceChar = ch;
          innerFenceLen = len;
          collected.push(l);
          j++;
          continue;
        }
        if (ch === innerFenceChar && len >= innerFenceLen && new RegExp(`^ {0,3}${ch}{${innerFenceLen},}\\s*$`).test(l)) {
          innerFenceChar = "";
          innerFenceLen = 0;
          collected.push(l);
          j++;
          continue;
        }
      }
      if (!innerFenceChar) {
        const closeIdx = scanLine(l);
        if (closeIdx !== -1) {
          collected.push(l.slice(0, closeIdx));
          const after = l.slice(closeIdx).replace(/^<\/details>/i, "");
          flushMd();
          segments.push(parseDetailsInner(openTag, collected.join("\n")));
          if (after.trim()) mdBuf.push(after);
          i = j + 1;
          foundClose = true;
          break;
        }
      }
      collected.push(l);
      j++;
    }
    if (!foundClose) {
      mdBuf.push(line);
      i++;
    }
  }
  flushMd();
  return segments;
}

function stripLeadingSentinel(content: unknown): void {
  if (!Array.isArray(content) || content.length === 0) return;
  const first = content[0] as Record<string, unknown>;
  if (first && first.type === "text" && typeof first.text === "string" && first.text.startsWith("\u200B")) {
    first.text = first.text.slice(1);
    if (first.text === "") content.shift();
  } else if (first && first.type === "link" && Array.isArray(first.content)) {
    stripLeadingSentinel(first.content);
  }
}

/** Parse canonical markdown (including multi-line `<details>` toggles) into body blocks. */
export async function parseMarkdownToBlocks(md: string): Promise<DocBlock[]> {
  if (md.trim() === "") return [];
  const segments = splitDetailsSegments(md);
  const out: DocBlock[] = [];
  for (const seg of segments) {
    if (seg.kind === "md") {
      if (seg.text.trim() === "") continue;
      const parsed = await ed.tryParseMarkdownToBlocks(seg.text);
      for (const b of parsed) if (!isFrontmatter(b)) out.push(b);
      continue;
    }
    const trimmedSummary = seg.summary.trim();
    const isToggleHeading = /^<h[1-6](?:\s|>)/i.test(trimmedSummary);
    let block: DocBlock | undefined;
    if (isToggleHeading || /^<p(?:\s|>)/i.test(trimmedSummary)) {
      const parsed = await ed.tryParseMarkdownToBlocks(`${seg.openTag}<summary>${trimmedSummary}</summary></details>`);
      block = parsed[0];
    } else {
      const shell = await ed.tryParseMarkdownToBlocks(`${seg.openTag}<summary>x</summary></details>`);
      block = shell[0];
      if (block) {
        if (trimmedSummary === "") {
          (block as { content: unknown }).content = [];
        } else {
          const inlineParsed = await ed.tryParseMarkdownToBlocks(`\u200B${trimmedSummary}`);
          const first = inlineParsed[0];
          const inlineContent = first && Array.isArray(first.content) ? first.content : [];
          stripLeadingSentinel(inlineContent);
          (block as { content: unknown }).content = inlineContent;
        }
      }
    }
    if (block && !isFrontmatter(block)) {
      const children = seg.body.trim() === "" ? [] : await parseMarkdownToBlocks(seg.body);
      (block as { children: DocBlock[] }).children = children;
      out.push(block);
    }
  }
  return out;
}

/**
 * Parse the model's markdown into body blocks; a frontmatter block can never come out of it.
 * Models copy the outline's `• ` bullet marker back into their markdown: read it as `- `.
 */
async function parseBody(md: string): Promise<DocBlock[]> {
  if (md.trim() === "") return [];
  const normalised = md.replace(/^(\s*)[•◦▪] /gm, "$1- ");
  return parseMarkdownToBlocks(normalised);
}

/** An anchor for the gap at `list[index]` (the block there, if any, comes *after* the gap) that an undo can use later. */
function anchorOf(at: Located): Anchor {
  const prev = at.list[at.index - 1];
  if (prev) return { after: prev.id };
  const next = at.list[at.index];
  if (next && !isFrontmatter(next)) return { before: next.id };
  if (at.parent === null) return { at: "start" };
  return { childOf: at.parent.id };
}

/** Splice `fresh` into the tree at `anchor` (mutating `tree`); the frontmatter block always stays first. */
function place(tree: DocBlock[], fresh: DocBlock[], anchor: Anchor): void {
  const fmFirst = tree[0] && isFrontmatter(tree[0]) ? 1 : 0;
  if (anchor.after !== undefined || anchor.before !== undefined) {
    const id = (anchor.after ?? anchor.before)!;
    const hit = locate(tree, id) ?? fail({ code: "unknown_block", id, nearest: nearest(tree, id) });
    let at = anchor.after !== undefined ? hit.index + 1 : hit.index;
    if (hit.list === tree && at < fmFirst) at = fmFirst;
    hit.list.splice(at, 0, ...fresh);
    return;
  }
  if (anchor.childOf !== undefined) {
    const hit = locate(tree, anchor.childOf) ?? fail({ code: "unknown_block", id: anchor.childOf, nearest: nearest(tree, anchor.childOf) });
    (hit.list[hit.index]!.children as DocBlock[]).splice(0, 0, ...fresh);
    return;
  }
  if (anchor.at === "start") tree.splice(fmFirst, 0, ...fresh);
  else tree.push(...fresh);
}

/** What {@link take} removed and where the first removed block sat. */
type Taken = { removed: DocBlock[]; anchor: Anchor; list: DocBlock[]; index: number };

/** Remove `ids` from the tree, in outline order; returns the removed blocks and the gap the first one left. */
function take(tree: DocBlock[], ids: string[]): Taken {
  if (ids.length === 0) fail({ code: "bad_edit", message: "blocks must name at least one block id" });
  for (const id of ids) {
    const hit = locate(tree, id) ?? fail({ code: "unknown_block", id, nearest: nearest(tree, id) });
    if (isFrontmatter(hit.list[hit.index]!)) fail({ code: "frontmatter_immutable", id });
  }
  const order = flatten(tree).map((b) => b.id);
  const sorted = [...new Set(ids)].sort((a, b) => order.indexOf(a) - order.indexOf(b));
  // Pre-order: the first id is never inside another removed block, and no removed block precedes it in its list.
  const first = locate(tree, sorted[0]!)!;
  const removed: DocBlock[] = [];
  for (const id of sorted) {
    // A block inside an already-removed one is gone with its parent.
    const hit = locate(tree, id);
    if (!hit) continue;
    removed.push(...hit.list.splice(hit.index, 1));
  }
  return { removed, anchor: anchorOf(first), list: first.list, index: first.index };
}

/**
 * §5.2: apply `edits` to the block tree and write it back in ONE transaction, so one tool call is one
 * update (`touched` = inserted ids). Throws {@link EditFailure} before touching the document; the
 * result's `undo` (a `restore` per edit, newest first) puts the exact prior blocks back.
 */
export async function edit(o: Open, edits: Edit[]): Promise<EditResult> {
  const tree = blocks(o);
  const inserted: string[] = [];
  const removedIds: string[] = [];
  const undo: Restore[] = [];
  for (const e of edits) {
    switch (e.op) {
      case "insert": {
        const given = [e.after !== undefined, e.before !== undefined, e.at !== undefined].filter(Boolean).length;
        if (given > 1) fail({ code: "bad_edit", message: "insert takes exactly one of after, before, at" });
        const fresh = await parseBody(e.markdown);
        if (fresh.length === 0) fail({ code: "bad_edit", message: "markdown parsed to no blocks" });
        const anchor: Anchor = given === 0 ? { at: "end" } : { after: e.after, before: e.before, at: e.at };
        place(tree, fresh, anchor);
        // Nothing to put back: the anchor is unused.
        undo.unshift({ op: "restore", remove: fresh.map((b) => b.id), blocks: [], anchor: {} });
        inserted.push(...fresh.map((b) => b.id));
        break;
      }
      case "replace": {
        const fresh = await parseBody(e.markdown);
        if (fresh.length === 0) fail({ code: "bad_edit", message: "markdown parsed to no blocks; use delete to remove blocks" });
        const t = take(tree, e.blocks);
        t.list.splice(t.index, 0, ...fresh);
        undo.unshift({ op: "restore", remove: fresh.map((b) => b.id), blocks: t.removed, anchor: t.anchor });
        inserted.push(...fresh.map((b) => b.id));
        removedIds.push(...t.removed.map((b) => b.id));
        break;
      }
      case "delete": {
        const t = take(tree, e.blocks);
        undo.unshift({ op: "restore", remove: [], blocks: t.removed, anchor: t.anchor });
        removedIds.push(...t.removed.map((b) => b.id));
        break;
      }
      case "move": {
        const given = [e.after !== undefined, e.before !== undefined, e.at !== undefined].filter(Boolean).length;
        if (given !== 1) fail({ code: "bad_edit", message: "move takes exactly one of after, before, at" });
        const target = e.after ?? e.before;
        if (target !== undefined && e.blocks.includes(target)) fail({ code: "bad_edit", message: `the anchor ${target} is one of the moved blocks` });
        const t = take(tree, e.blocks);
        place(tree, t.removed, { after: e.after, before: e.before, at: e.at });
        // Not `inserted`: the blocks keep their ids and their authors; the undo puts them back where they were.
        // ponytail: one anchor per edit — a non-contiguous run comes back contiguous at the first gap (as delete's undo does).
        undo.unshift({ op: "restore", remove: t.removed.map((b) => b.id), blocks: t.removed, anchor: t.anchor });
        break;
      }
      case "restore": {
        // Stored by an earlier `edit` of this helper: exact block JSON, ids included.
        const stored = e.blocks as DocBlock[];
        const t = e.remove.length > 0 ? take(tree, e.remove) : null;
        if (stored.length > 0) place(tree, stored, e.anchor);
        undo.unshift({ op: "restore", remove: stored.map((b) => b.id), blocks: t?.removed ?? [], anchor: t?.anchor ?? {} });
        inserted.push(...stored.map((b) => b.id));
        if (t) removedIds.push(...t.removed.map((b) => b.id));
        break;
      }
      default:
        fail({ code: "bad_edit", message: `unknown edit op ${JSON.stringify(e)}` });
    }
  }
  // A body emptied by a delete keeps one paragraph, as an import does; the reveal never keys on it.
  const fmOnly = tree.length === 0 || (tree.length === 1 && isFrontmatter(tree[0]!));
  if (fmOnly) tree.push(emptyParagraph());
  const touched = [...inserted];
  const origin: Origin = { helper: true, touched };
  o.ydoc.transact(() => {
    ed.blocksToYXmlFragment(tree, o.fragment);
  }, origin);
  return { inserted, removed: removedIds, touched, undo };
}
/** Whitespace-insensitive markdown keys for LCS alignment (§4.4). */
function blockKeys(bs: DocBlock[]): string[] {
  return bs.map((b) => blocksToMarkdown([b]).replace(/\s+/g, " ").trim());
}

/** Longest common subsequence over equal keys → pairs of (old index, new index). */
export function lcs(a: string[], b: string[]): [number, number][] {
  const n = a.length;
  const m = b.length;
  const dp: Uint32Array[] = Array.from({ length: n + 1 }, () => new Uint32Array(m + 1));
  for (let i = n - 1; i >= 0; i--) {
    for (let j = m - 1; j >= 0; j--) {
      dp[i]![j] = a[i] === b[j] ? dp[i + 1]![j + 1]! + 1 : Math.max(dp[i + 1]![j]!, dp[i]![j + 1]!);
    }
  }
  const out: [number, number][] = [];
  let i = 0;
  let j = 0;
  while (i < n && j < m) {
    if (a[i] === b[j]) {
      out.push([i, j]);
      i++;
      j++;
    } else if (dp[i + 1]![j]! >= dp[i]![j + 1]!) i++;
    else j++;
  }
  return out;
}

function emptyParagraph(): DocBlock {
  return { id: crypto.randomUUID(), type: "paragraph", props: { backgroundColor: "default", textColor: "default", textAlignment: "left" }, content: [], children: [] } as DocBlock;
}

function frontmatterBlock(yaml: string, id: string = crypto.randomUUID()): DocBlock {
  return { id, type: "frontmatter", props: { yaml }, content: undefined, children: [] } as DocBlock;
}

/**
 * Import `text` (§4.4): parse the body to blocks, then in ONE transaction (origin {@link ORIGIN})
 * rewrite the fragment so unchanged blocks keep their ids and formatting (y-prosemirror's
 * structural diff leaves equal nodes untouched). Returns how many body blocks changed.
 */
export async function importMarkdown(o: Open, text: string, mode: ImportMode, frontmatter: boolean): Promise<ImportResult> {
  const old = blocks(o);
  const first = old[0];
  const oldFm = first && isFrontmatter(first) ? first : null;
  const oldBody = oldFm ? old.slice(1) : old;

  const split = frontmatter ? splitFrontmatter(text) : { header: null, body: text };
  // The parser never yields a frontmatter block; a stray one from a hand-built document is dropped.
  const fresh = split.body.trim() === "" ? [] : await parseMarkdownToBlocks(split.body);

  const touched: string[] = [];
  let body: DocBlock[];
  let changed = 0;
  if (mode === "replace" || oldBody.length === 0) {
    body = fresh;
    changed = fresh.length;
  } else if (mode === "append") {
    body = [...oldBody, ...fresh];
    changed = fresh.length;
  } else {
    const oldKeys = blockKeys(oldBody);
    const newKeys = blockKeys(fresh);
    const pairs = lcs(oldKeys, newKeys);
    const keep: Record<number, DocBlock> = {};
    for (const [oi, ni] of pairs) keep[ni] = oldBody[oi]!;
    body = fresh.map((b, ni) => keep[ni] ?? b);
    changed = fresh.length - pairs.length;
  }
  for (const b of body) if (!oldBody.some((ob) => ob.id === b.id)) touched.push(b.id);
  if (body.length === 0) {
    const p = emptyParagraph();
    body = [p];
    touched.push(p.id);
  }

  // Frontmatter (§4.5): the header maps onto the one block, keeping its id; no header keeps the block as is.
  let fm: DocBlock | null = oldFm;
  if (frontmatter) {
    const header = split.header ?? "";
    if (oldFm === null) {
      fm = frontmatterBlock(header);
      touched.push(fm.id);
    } else if (normalizeHeader(oldFm.props.yaml) !== normalizeHeader(header)) {
      fm = frontmatterBlock(header, oldFm.id);
      touched.push(oldFm.id);
    }
  }

  const next = fm ? [fm, ...body] : body;
  const origin: Origin = { helper: true, touched, changed, total: fresh.length };
  o.ydoc.transact(() => {
    ed.blocksToYXmlFragment(next, o.fragment);
  }, origin);
  return { changed, total: fresh.length, touched };
}

/** Header equality up to formatting: parsed entries re-emitted. */
function normalizeHeader(yaml: string): string {
  return emitHeader(parseHeader(yaml));
}

/** Plain text of a block's inline content. */
export function textOf(b: DocBlock): string {
  const c: unknown = b.content;
  if (!c) return "";
  if (Array.isArray(c)) return c.map(inlineText).join("");
  if (typeof c === "object" && "type" in c && c.type === "tableContent" && "rows" in c && Array.isArray(c.rows)) {
    const rows = c.rows as { cells: unknown[] }[];
    const first = rows[0]?.cells ?? [];
    const cols = first.length;
    const head = first.map((cell) => cellText(cell)).join(" | ");
    return `[table ${rows.length}×${cols}] ${head}`;
  }
  return "";
}

function cellText(cell: unknown): string {
  if (Array.isArray(cell)) return cell.map(inlineText).join("");
  if (cell && typeof cell === "object" && "content" in cell && Array.isArray(cell.content)) return cell.content.map(inlineText).join("");
  return "";
}

function inlineText(node: unknown): string {
  if (!node || typeof node !== "object") return "";
  if ("text" in node && typeof node.text === "string") return node.text;
  if ("content" in node && Array.isArray(node.content)) return node.content.map(inlineText).join("");
  return "";
}

const TRUNCATE = 120;

function inlineHasRichStyle(content: unknown): boolean {
  if (!Array.isArray(content)) return false;
  for (const node of content) {
    if (!node || typeof node !== "object") continue;
    if ("styles" in node && node.styles && typeof node.styles === "object") {
      const s = node.styles as InlineStyles;
      if (s.underline) return true;
      if (s.textColor && s.textColor !== "default") return true;
      if (s.backgroundColor && s.backgroundColor !== "default") return true;
    }
    if ("content" in node && inlineHasRichStyle(node.content)) return true;
  }
  return false;
}

/** True when a block carries colour, underline, or non-left alignment so outline can hint `{styled}`. */
function hasRichStyle(b: DocBlock): boolean {
  const props = b.props as Record<string, unknown>;
  if (typeof props.textColor === "string" && props.textColor !== "default") return true;
  if (typeof props.backgroundColor === "string" && props.backgroundColor !== "default") return true;
  if (typeof props.textAlignment === "string" && props.textAlignment !== "left") return true;
  if (Array.isArray(b.content) && inlineHasRichStyle(b.content)) return true;
  if (b.type === "table" && b.content && typeof b.content === "object" && "rows" in b.content) {
    const tc = b.content as unknown as TableContentShape;
    for (const row of tc.rows) {
      for (const raw of row.cells) {
        const cell = normalizeTableCell(raw);
        if (cell.textColor !== "default" || cell.backgroundColor !== "default" || cell.textAlignment !== "left") return true;
        if (inlineHasRichStyle(cell.content)) return true;
      }
    }
  }
  return false;
}

/** §5.1 tag for a block type; paragraphs carry none, bullets a `•`, toggles `[toggle]`. */
function tag(b: DocBlock): string {
  switch (b.type) {
    case "paragraph":
      return "";
    case "heading":
      return `[h${String(b.props.level)}] `;
    case "bulletListItem":
      return "• ";
    case "toggleListItem":
      return "[toggle] ";
    case "numberedListItem":
      return "1. ";
    case "checkListItem":
      return b.props.checked ? "[x] " : "[ ] ";
    case "codeBlock":
      return `[code${b.props.language ? `:${String(b.props.language)}` : ""}] `;
    case "table":
      return "";
    default:
      return `[${b.type}] `;
  }
}

function outlineLine(b: DocBlock): string {
  const suffix = hasRichStyle(b) ? " {styled}" : "";
  if (b.type === "codeBlock") {
    const lines = textOf(b).split("\n");
    return `${tag(b)}${lines[0] ?? ""}${lines.length > 1 ? ` … (${lines.length} lines)` : ""}`;
  }
  if (b.type === "table") return `${textOf(b)}${suffix}`;
  if (b.type === "image") {
    const label = b.props.caption || b.props.name || b.props.url;
    if (!label) return `[image]${suffix}`;
    return `[image] ${label.length > TRUNCATE ? `${label.slice(0, TRUNCATE)}…` : label}${suffix}`;
  }
  if (b.type === "file") {
    const label = b.props.name || b.props.caption || b.props.url;
    if (!label) return `[file]${suffix}`;
    return `[file] ${label.length > TRUNCATE ? `${label.slice(0, TRUNCATE)}…` : label}${suffix}`;
  }
  const t = textOf(b);
  return `${tag(b)}${t.length > TRUNCATE ? `${t.slice(0, TRUNCATE)}…` : t}${suffix}`;
}

/** The compact addressable view (§5.1). */
export function outline(o: Open, depth = Infinity): { outline: string; blocks: OutlineBlock[] } {
  const bs = blocks(o);
  const lines: string[] = [];
  const tree: OutlineBlock[] = [];
  const walk = (list: DocBlock[], level: number, into: OutlineBlock[]) => {
    for (const b of list) {
      if (isFrontmatter(b)) {
        const entries = parseHeader(b.props.yaml);
        const parts = ["type", "title", "tags"]
          .map((k) => [k, get(entries, k)] as const)
          .filter((kv): kv is readonly [string, string] => kv[1] !== null && kv[1] !== "")
          .map(([k, v]) => (k === "title" ? `title="${v}"` : `${k}=${v.replace(/, /g, ",")}`));
        lines.push(`[fm] ${parts.join(" ")}`);
        into.push({ id: b.id, type: "frontmatter", text: parts.join(" "), children: [] });
        continue;
      }
      const line = outlineLine(b);
      lines.push(`${"  ".repeat(level)}${b.id} ${line}`);
      const node: OutlineBlock = { id: b.id, type: b.type, text: line, children: [] };
      into.push(node);
      if (level + 1 < depth && b.children.length > 0) walk(b.children as DocBlock[], level + 1, node.children);
    }
  };
  walk(bs, 0, tree);
  return { outline: lines.join("\n"), blocks: tree };
}
