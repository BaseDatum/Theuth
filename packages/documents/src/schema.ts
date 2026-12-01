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
 * attachment paths (`attachments/<sha16>.<ext>`) are not resolved against `document.baseURI`.
 */
export function parseImageBlock(element: HTMLElement) {
  const parsed = rawImageParse(element);
  if (!parsed) return undefined;
  const img = element.tagName === "IMG" ? element : element.querySelector("img");
  if (!img) return parsed;
  const rawSrc = img.getAttribute("src")?.trim() || undefined;
  return { ...parsed, url: rawSrc };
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

function isRelativeAttachmentHref(href: string): boolean {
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
 * Parse `<embed>`, `<figure><embed>`, standalone `<a href="attachments/...">`, or a paragraph whose
 * sole content is a single `<a href="attachments/...">` (the markdown `[name](attachments/<sha>.<ext>)`
 * export of a file block). Reads `getAttribute("src")` / `getAttribute("href")` so relative attachment
 * paths are never resolved against `document.baseURI`.
 */
export function parseFileBlock(element: HTMLElement) {
  if (element.tagName === "EMBED" || element.tagName === "FIGURE") {
    const parsed = rawFileParse(element);
    if (!parsed) return undefined;
    const embed = element.tagName === "EMBED" ? element : element.querySelector("embed");
    if (!embed) return parsed;
    const rawSrc = embed.getAttribute("src")?.trim() || undefined;
    return { ...parsed, url: rawSrc };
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
    if (parentTag && /^(?:P|LI|H[1-6]|BLOCKQUOTE|TD|TH|SPAN|STRONG|EM|DEL|CODE)$/.test(parentTag)) {
      return undefined;
    }
    return parseAttachmentAnchor(element);
  }

  return undefined;
}

/**
 * Export a file block as `<a href="url">name</a>` (or wrapped with `<p>caption</p>`), falling back to the
 * basename (`filenameFromURL(url)`) when `name` is empty so `text !== href` and markdown always emits `[label](url)`
 * instead of collapsing a matching relative path to plain text.
 */
export const fileToExternalHTML: NonNullable<typeof rawFileSpec.implementation.toExternalHTML> = (block) => {
  if (!block.props.url) {
    return { dom: document.createElement("embed") };
  }
  const label = block.props.name || filenameFromURL(block.props.url) || block.props.url;
  const link = document.createElement("a");
  link.setAttribute("href", block.props.url);
  link.textContent = label;
  if (block.props.caption) {
    const wrapper = document.createElement("div");
    const cap = document.createElement("p");
    cap.textContent = block.props.caption;
    wrapper.appendChild(link);
    wrapper.appendChild(cap);
    return { dom: wrapper };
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
    styleSpecs: defaultStyleSpecs,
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
