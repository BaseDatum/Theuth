import { expect, test } from 'vitest'
import { asInlineScript } from './inline-script'

test('asInlineScript leaves no byte the HTML parser rewrites and keeps what the code means', () => {
  const cases = [
    '[1, 2].map((a) => `\0${a}\0${"b"}\x01\x7f`)', // raw controls in a template, as the minifier writes them
    '"\0" + "\\\0" + "\\\\\x02"', // raw, identity-escaped, and after an escaped backslash
    '/[\0-\x08]/.test("\x05")',
    '`a\r\nb\rc`', // a template's CR and CRLF already mean LF
    '"x\\\r\ny"', // a line continuation over CRLF
  ]
  for (const code of cases) {
    const safe = asInlineScript(code)
    expect(safe, code).not.toMatch(/[\0\r\x01-\x08\x0e-\x1f\x7f]/)
    expect(new Function(`return ${safe}`)(), code).toEqual(new Function(`return ${code}`)())
  }
})
