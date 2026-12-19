// Design 251 §6 T4: the chat host pins the guest page's one inline script by the sha256 of its text, and the browser
// hashes that text as the HTML parser leaves it: CR and CRLF become LF, and in script data a NUL becomes U+FFFD. The
// Oxc minifier writes a `\0` escape inside a template literal back out as a raw NUL (`\0${name}\0${value}` and the
// like), which both broke the page's hash (a blank guest page) and changed what the code means. `vite.chat-guest.
// config.ts` runs these two plugins around `vite-plugin-singlefile`: escape the script before it is inlined, then
// refuse a page that still holds a byte the parser rewrites.

import type { Plugin } from 'vite'

const CONTROL = /(\\*)([\x00-\x08\x0e-\x1f\x7f])/g

/** `code` as it can sit inline in HTML unchanged by the parser, meaning the same: every raw C0 control that is not JS
 * whitespace or a line terminator (so not tab, LF, VT, FF, CR), and DEL, becomes a `\xNN` escape, and CRLF and lone CR
 * become LF. Outside comments (where it is inert) such a control can only sit in a string, template or regular
 * expression literal, and `\xNN` means the same character in each; one after an odd run of backslashes was an identity
 * escape for itself, so that backslash goes. A CR means LF wherever it is legal (line terminator, line continuation,
 * template text). Tagged template raw text would change, but the minifier copies that verbatim from the sources, which
 * hold no raw control. */
export function asInlineScript(code: string): string {
  return code
    .replace(CONTROL, (_, slashes: string, c: string) => {
      const hex = `\\x${c.charCodeAt(0).toString(16).padStart(2, '0')}`
      return (slashes.length % 2 ? slashes.slice(1) : slashes) + hex
    })
    .replace(/\r\n?/g, '\n')
}

/** Rewrites every JS chunk with {@link asInlineScript}; runs before `vite-plugin-singlefile` inlines them. */
export function inlineSafeScripts(): Plugin {
  return {
    name: 'theuth:chat-guest-inline-safe',
    generateBundle(_options, bundle) {
      for (const chunk of Object.values(bundle)) if (chunk.type === 'chunk') chunk.code = asInlineScript(chunk.code)
    },
  }
}

/** Fails the build when an emitted page holds a NUL or CR, so the CSP hash the engine computes over the script's bytes
 * is the one the browser computes. List it after `viteSingleFile` so it sees the inlined page. */
export function refuseParserRewrites(): Plugin {
  return {
    name: 'theuth:chat-guest-no-parser-rewrites',
    enforce: 'post',
    generateBundle: {
      order: 'post',
      handler(_options, bundle) {
        for (const file of Object.values(bundle)) {
          if (file.type !== 'asset' || !file.fileName.endsWith('.html')) continue
          const html = typeof file.source === 'string' ? file.source : new TextDecoder().decode(file.source)
          const at = html.search(/[\0\r]/)
          if (at >= 0)
            this.error(
              `${file.fileName}: ${html[at] === '\0' ? 'NUL' : 'CR'} at offset ${at} (…${JSON.stringify(html.slice(Math.max(0, at - 40), at + 20))}…): the HTML parser rewrites it, so the inline script's CSP hash would not match`,
            )
        }
      },
    },
  }
}
