import { describe, expect, test } from 'vitest'
import { cleanName, displayKey, keyChars, keyComplete, keyFromPaste, tokenFromHash } from './key'

describe('access key entry', () => {
  test('pasted keys in any case, spacing or dash style normalise to the 8 key characters', () => {
    expect(keyChars('abcd-efgh')).toBe('ABCDEFGH')
    expect(keyChars('  ABCD EFGH\n')).toBe('ABCDEFGH')
  })
  test('a pasted message carrying the key yields just the key', () => {
    expect(keyFromPaste('Key: ABCD–EFGH (expires in 24h)')).toBe('ABCDEFGH')
    expect(keyFromPaste('abcd efgh')).toBe('ABCDEFGH')
    expect(keyFromPaste('AB')).toBe('AB')
  })
  test('characters outside the key alphabet (0 O 1 I, symbols) are dropped, never mapped', () => {
    expect(keyChars('A0B1CIDO')).toBe('ABCD')
  })
  test('input is capped at 8 characters', () => {
    expect(keyChars('ABCDEFGHJK')).toBe('ABCDEFGH')
  })
  test('displayed as ABCD-EFGH, the dash appearing once a fifth character is typed', () => {
    expect(displayKey('ABC')).toBe('ABC')
    expect(displayKey('ABCD')).toBe('ABCD')
    expect(displayKey('ABCDE')).toBe('ABCD-E')
    expect(displayKey('ABCDEFGH')).toBe('ABCD-EFGH')
  })
  test('complete only at 8 characters', () => {
    expect(keyComplete('ABCDEFG')).toBe(false)
    expect(keyComplete('ABCDEFGH')).toBe(true)
  })
})

describe('display name', () => {
  test('trimmed, control and bidi-override characters stripped, capped at 40 scalars', () => {
    expect(cleanName('  Ana  ')).toBe('Ana')
    expect(cleanName('A\u202Ena\u0007')).toBe('Ana')
    expect([...cleanName('\u{1F600}'.repeat(50))].length).toBe(40)
    expect(cleanName(' \u200F ')).toBe('')
  })
})

describe('link token', () => {
  test('read from the fragment only when it is a 22-char base64url token', () => {
    expect(tokenFromHash('#Q2hhdFNoYXJlVG9rZW4xAA')).toBe('Q2hhdFNoYXJlVG9rZW4xAA')
    expect(tokenFromHash('#Q2hhdFNoYXJlVG9rZW4x')).toBeNull()
    expect(tokenFromHash('')).toBeNull()
    expect(tokenFromHash('#Q2hhdFNoYXJlVG9rZW4xA+')).toBeNull()
  })
})
