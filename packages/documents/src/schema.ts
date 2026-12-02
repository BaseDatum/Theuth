/**
 * The one block schema every theuth document uses (design 59 §9.2, §4.5): BlockNote's
 * defaults minus the video/audio media blocks plus the custom `frontmatter`
 * block a knowledge document carries first.
 *
 * Imported by the helper (`inproc.ts`, headless, embedded in `t`) and by the desktop UI, so this file
 * must stay free of Node-only and React imports. The frontmatter block's *config*
 * (type, props, content) is shared; its *render* is not: the helper renders a bare
 * `<div>`, the UI a React form (`createReactBlockSpec(frontmatterConfig, …)`). Both
 * produce the same ProseMirror schema, which is all Yjs and the converters care about.
 */
import {
  type BlockNoDefaults,
  BlockNoteSchema,
  type BlockSpec,
  type PartialBlockNoDefaults,
  createBlockConfig,
  createBlockSpec,
  createFileBlockConfig,
  createImageBlockConfig,
  createStyleSpec,
  defaultBlockSpecs,
  defaultInlineContentSpecs,
  defaultStyleSpecs,
  fileParse,
  filenameFromURL,
  imageParse,
  imageRender,
  imageToExternalHTML,
} from "@blocknote/core";

/** Name of the `Y.XmlFragment` a document's blocks live in (59 §4.2 `fragment`). */
export const FRAGMENT = "document-store";

/**
 * The link gate of every editor over this schema (design 71 §2.3): BlockNote drops hrefs outside its URI allowlist
 * at import, paste and export, which would strip a board's `code:` anchors on `doc_insert`. Its default list plus
 * `code:` — `code:<path>[#L…]` is a root-relative reference the board reader resolves, never navigation — and
 * `theuth:` (144 §6: citations `theuth://notes/<id>#<block>` must survive import, paste and export); relative
 * hrefs (no scheme) stay allowed as before. (`isAllowedUri` is typed but not exported by 0.54.2's runtime.)
 */
export const links = {
  isValidLink: (href: string) =>
    !/^[a-z][a-z0-9+.-]*:/i.test(href) || /^(?:https?|ftps?|mailto|tel|callto|sms|cid|xmpp|code|theuth):/i.test(href),
};

/** The frontmatter block's config: one prop, the YAML header text (authoritative). */
export const frontmatterConfig = createBlockConfig(() => ({
  type: "frontmatter" as const,
  propSchema: { yaml: { default: "" } },
  content: "none" as const,
}))();

/** Headless frontmatter spec (no visual); the UI substitutes its React implementation. */
export const frontmatterSpec = createBlockSpec(frontmatterConfig, {
  meta: { selectable: false, isolating: true },
  render: () => {
    const dom = document.createElement("div");
    dom.dataset.frontmatter = "";
    return { dom };
  },
  // Never part of the exported markdown: the helper writes the YAML header itself (§4.5).
  toExternalHTML: () => ({ dom: document.createElement("span") }),
})();

/** The image block's config (BlockNote's default); shared between headless helper and UI. */
export const imageConfig = createImageBlockConfig({});

const rawImageParse = imageParse();

/**
 * Parse `<img>` / `<figure>` reading `getAttribute("src")` rather than `el.src` so relative
 * attachment paths (`attachments/<sha16>.<ext>`) are not resolved against `document.baseURI`,
 * and preserving `width` (`previewWidth`) and `data-show-preview="false"` (`showPreview`).
 */
export function parseImageBlock(element: HTMLElement) {
  const parsed = rawImageParse(element);
  if (!parsed) return undefined;
  const img = element.tagName === "IMG" ? element : element.querySelector("img");
  if (!img) return parsed;
  const rawSrc = img.getAttribute("src")?.trim() || undefined;
  const rawWidth = img.getAttribute("width")?.trim();
  const parsedWidth = rawWidth && /^\d+$/.test(rawWidth) ? Number(rawWidth) : undefined;
  const previewWidth = parsedWidth && parsedWidth > 0 ? parsedWidth : parsed.previewWidth;
  const showPreviewAttr = img.getAttribute("data-show-preview") ?? element.getAttribute("data-show-preview");
  return {
    ...parsed,
    url: rawSrc,
    ...(previewWidth !== undefined ? { previewWidth } : {}),
    ...(showPreviewAttr === "false" ? { showPreview: false } : {}),
  };
}

/** Default image spec with relative-src-preserving parser; the UI substitutes a pinning render. */
export const imageSpec = createBlockSpec(imageConfig, {
  meta: {
    fileBlockAccept: ["image/*"],
  },
  parse: parseImageBlock,
  render: imageRender(),
  toExternalHTML: imageToExternalHTML(),
  runsBefore: ["file"],
})();

/** The file block's config (BlockNote's default); shared between headless helper and UI. */
export const fileConfig = createFileBlockConfig();

const rawFileParse = fileParse();
const rawFileSpec = defaultBlockSpecs.file;

export function isRelativeAttachmentHref(href: string): boolean {
  if (!href.startsWith("attachments/")) return false;
  const rest = href.slice("attachments/".length);
  if (!rest || rest.includes("\\")) return false;
  return rest.split("/").every((p) => p !== "" && p !== "." && p !== "..");
}

function parseAttachmentAnchor(anchor: HTMLElement): { url: string; name: string } | undefined {
  const rawHref = anchor.getAttribute("href")?.trim() || "";
  if (!isRelativeAttachmentHref(rawHref)) return undefined;
  const text = anchor.textContent?.trim() || "";
  return { url: rawHref, name: text === rawHref ? "" : text };
}

/**
 * Parse `<embed>`, `<figure><embed>`, `<figure><a href="…">name</a>[<figcaption>…</figcaption>]</figure>`,
 * standalone `<a href="attachments/...">`, or a paragraph whose sole content is a single
 * `<a href="attachments/...">` (the markdown `[name](attachments/<sha>.<ext>)` export of a file block).
 * Reads `getAttribute("src")` / `getAttribute("href")` so relative attachment paths are never resolved
 * against `document.baseURI`.
 */
export function parseFileBlock(element: HTMLElement) {
  if (element.tagName === "EMBED") {
    const parsed = rawFileParse(element);
    if (!parsed) return undefined;
    const rawSrc = element.getAttribute("src")?.trim() || undefined;
    const rawName = element.getAttribute("data-name")?.trim() || element.getAttribute("title")?.trim() || undefined;
    return { ...parsed, url: rawSrc, ...(rawName ? { name: rawName } : {}) };
  }

  if (element.tagName === "FIGURE") {
    const embed = element.querySelector("embed");
    if (embed) {
      const parsed = rawFileParse(element);
      if (!parsed) return undefined;
      const rawSrc = embed.getAttribute("src")?.trim() || undefined;
      const rawName = embed.getAttribute("data-name")?.trim() || embed.getAttribute("title")?.trim() || undefined;
      return { ...parsed, url: rawSrc, ...(rawName ? { name: rawName } : {}) };
    }
    if (element.querySelector("img, video, audio")) return undefined;
    const anchor = element.querySelector("a[href]");
    if (!anchor) return undefined;
    const rawHref = anchor.getAttribute("href")?.trim() || "";
    if (!rawHref) return undefined;
    const text = anchor.textContent?.trim() || "";
    const name = text === rawHref ? "" : text;
    const caption = element.querySelector("figcaption")?.textContent ?? undefined;
    const bgAttr = element.getAttribute("data-background-color")?.trim();
    const backgroundColor = bgAttr && bgAttr !== "default" ? bgAttr : element.style.backgroundColor || undefined;
    return {
      url: rawHref,
      name,
      ...(caption ? { caption } : {}),
      ...(backgroundColor ? { backgroundColor } : {}),
    };
  }

  if (element.tagName === "P") {
    if (element.parentElement?.tagName === "LI") return undefined;
    let anchor: HTMLElement | null = null;
    for (const node of Array.from(element.childNodes)) {
      if (node.nodeType === 3) {
        if (node.textContent?.trim()) return undefined;
        continue;
      }
      if (node.nodeType === 1 && (node as HTMLElement).tagName === "A") {
        if (anchor) return undefined;
        anchor = node as HTMLElement;
        continue;
      }
      return undefined;
    }
    if (!anchor) return undefined;
    return parseAttachmentAnchor(anchor);
  }

  if (element.tagName === "A") {
    const parentTag = element.parentElement?.tagName;
    if (parentTag && /^(?:P|LI|H[1-6]|BLOCKQUOTE|TD|TH|SPAN|STRONG|EM|DEL|CODE|FIGURE)$/.test(parentTag)) {
      return undefined;
    }
    return parseAttachmentAnchor(element);
  }

  return undefined;
}

/**
 * Export a file block as `<a href="url">name</a>` for plain relative attachments, or as
 * `<figure[ data-background-color="..."]><a href="url">name</a>[<figcaption>caption</figcaption>]</figure>`
 * when captioned, colored, or pointing to an external URL so re-import reconstructs a single file block.
 * Falls back to the basename (`filenameFromURL(url)`) when `name` is empty so `text !== href`.
 */
export const fileToExternalHTML: NonNullable<typeof rawFileSpec.implementation.toExternalHTML> = (block) => {
  if (!block.props.url) {
    return { dom: document.createElement("embed") };
  }
  const label = block.props.name || filenameFromURL(block.props.url) || block.props.url;
  const link = document.createElement("a");
  link.setAttribute("href", block.props.url);
  link.textContent = label;
  const hasBg = Boolean(block.props.backgroundColor && block.props.backgroundColor !== "default");
  if (block.props.caption || !isRelativeAttachmentHref(block.props.url) || hasBg) {
    const fig = document.createElement("figure");
    if (hasBg) fig.setAttribute("data-background-color", block.props.backgroundColor);
    fig.appendChild(link);
    if (block.props.caption) {
      const cap = document.createElement("figcaption");
      cap.textContent = block.props.caption;
      fig.appendChild(cap);
    }
    return { dom: fig };
  }
  return { dom: link };
};

/** Default file spec with relative-url-preserving parser; the UI substitutes a pinning/clickable render. */
export const fileSpec = createBlockSpec(fileConfig, {
  meta: {
    fileBlockAccept: ["*/*"],
  },
  parse: parseFileBlock,
  render: rawFileSpec.implementation.render,
  toExternalHTML: fileToExternalHTML,
  runsBefore: ["paragraph"],
})();

/** Every default block the schema keeps (59 §9.2); `toggleListItem` allowed, exports as a bullet. */
const {
  audio: _audio,
  file: _file,
  image: _image,
  video: _video,
  ...keptBlockSpecs
} = defaultBlockSpecs;

/**
 * Inline `textColor` and `backgroundColor` style specs extended to read `data-text-color` /
 * `data-background-color` attributes in addition to inline CSS `style`, so semantic BlockNote
 * color names (`red`, `yellow`, …) round-trip losslessly through `<span data-text-color="…">`.
 */
const textColorSpec = createStyleSpec(
  { type: "textColor", propSchema: "string" },
  {
    render: () => {
      const dom = document.createElement("span");
      return { dom, contentDOM: dom };
    },
    toExternalHTML: (value: string) => {
      const dom = document.createElement("span");
      if (value && value !== "default") {
        dom.setAttribute("data-text-color", value);
        dom.style.color = value;
      }
      return { dom, contentDOM: dom };
    },
    parse: (el) => {
      if (el.tagName !== "SPAN") return undefined;
      const attr = el.getAttribute("data-text-color")?.trim();
      if (attr && attr !== "default") return attr;
      return el.style.color || undefined;
    },
  },
);

const backgroundColorSpec = createStyleSpec(
  { type: "backgroundColor", propSchema: "string" },
  {
    render: () => {
      const dom = document.createElement("span");
      return { dom, contentDOM: dom };
    },
    toExternalHTML: (value: string) => {
      const dom = document.createElement("span");
      if (value && value !== "default") {
        dom.setAttribute("data-background-color", value);
        dom.style.backgroundColor = value;
      }
      return { dom, contentDOM: dom };
    },
    parse: (el) => {
      if (el.tagName !== "SPAN") return undefined;
      const attr = el.getAttribute("data-background-color")?.trim();
      if (attr && attr !== "default") return attr;
      return el.style.backgroundColor || undefined;
    },
  },
);

export const documentStyleSpecs = {
  ...defaultStyleSpecs,
  textColor: textColorSpec,
  backgroundColor: backgroundColorSpec,
};

/**
 * Build the schema around a frontmatter spec whose config is {@link frontmatterConfig}. `codeBlock`, `image`, and
 * `file` may be substituted the same way (UI: languages table + diagram render; pinned attachment renders), provided
 * their configs match the defaults.
 */
export function createDocumentSchema(
  frontmatter: BlockSpec<"frontmatter", typeof frontmatterConfig.propSchema, "none">,
  codeBlock: BlockSpec<"codeBlock", { language: { default: string } }, "plain"> = keptBlockSpecs.codeBlock,
  image: BlockSpec<"image", typeof imageConfig.propSchema, "none"> = imageSpec,
  file: BlockSpec<"file", typeof fileConfig.propSchema, "none"> = fileSpec,
) {
  return BlockNoteSchema.create({
    blockSpecs: { ...keptBlockSpecs, codeBlock, image, file, frontmatter },
    inlineContentSpecs: defaultInlineContentSpecs,
    styleSpecs: documentStyleSpecs,
  });
}

/** The schema with the headless frontmatter block (the helper's; also the type source). */
export const schema = createDocumentSchema(frontmatterSpec);

export type DocumentSchema = typeof schema;
export type DocBlock = BlockNoDefaults<
  DocumentSchema["blockSchema"],
  DocumentSchema["inlineContentSchema"],
  DocumentSchema["styleSchema"]
>;
export type PartialDocBlock = PartialBlockNoDefaults<
  DocumentSchema["blockSchema"],
  DocumentSchema["inlineContentSchema"],
  DocumentSchema["styleSchema"]
>;

/** Block types the slash menu offers (59 §9.3): the schema minus `frontmatter`. */
export const SLASH_MENU_BLOCKS = [
  "paragraph",
  "heading",
  "bulletListItem",
  "numberedListItem",
  "checkListItem",
  "toggleListItem",
  "codeBlock",
  "table",
  "quote",
  "divider",
  "image",
  "file",
] as const;
