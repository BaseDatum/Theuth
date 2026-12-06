import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { expect, test } from 'vitest'
import {
  type ChunkResult,
  EXIT_FAILED,
  EXIT_INFRA,
  EXIT_OK,
  type SweepOutcome,
  discoverChunks,
  exitCodeFor,
  firstStackLine,
  formatReport,
  groupFailures,
  isExpectedError,
  TINY_CHUNK_BYTES,
  isTinyChunk,
  selectRepresentatives,
  staticImports,
} from '../../scripts/chunk-sweep-lib'

const ok = (chunk: string): ChunkResult => ({ chunk, ok: true })
const fail = (chunk: string, message: string, frame = 'at vendor-recharts-AAA.js:1:2'): ChunkResult => ({
  chunk,
  ok: false,
  message,
  stack: `TypeError: ${message}\n    ${frame}\n    at other.js:3:4`,
})
const outcome = (results: ChunkResult[], total = results.length): SweepOutcome => ({ total, results })

test('whitelist accepts the index "#root missing" and nothing else', () => {
  expect(isExpectedError('assets/index-Dk3a9.js', 'Error: #root missing')).toBe(true)
  expect(isExpectedError('assets/index-Dk3a9.js', 'w is not a function')).toBe(false)
  // Same message from any other chunk is a real failure, including look-alike names and nested paths.
  expect(isExpectedError('assets/Costs-Dk3a9.js', '#root missing')).toBe(false)
  expect(isExpectedError('assets/reindex-Dk3a9.js', '#root missing')).toBe(false)
  expect(isExpectedError('assets/sub/index-Dk3a9.js', '#root missing')).toBe(true)
})

test('an expected index failure alone does not fail the sweep; the same error elsewhere does', () => {
  const index = fail('assets/index-1.js', '#root missing')
  expect(exitCodeFor(outcome([ok('assets/a.js'), index]))).toBe(EXIT_OK)
  expect(exitCodeFor(outcome([ok('assets/a.js'), index, fail('assets/Costs-2.js', '#root missing')]))).toBe(EXIT_FAILED)
  expect(formatReport(outcome([ok('assets/a.js'), index]))).toContain('2/2 chunks ok')
})

test('groups failures by message and first stack frame, largest group first', () => {
  const results = [
    fail('assets/Costs-1.js', 'w is not a function'),
    fail('assets/Usage-2.js', 'w is not a function'),
    fail('assets/Other-3.js', 'w is not a function', 'at vendor-blocknote-BBB.js:9:9'),
    fail('assets/Big-4.js', 'x is undefined'),
    fail('assets/index-5.js', '#root missing'),
    ok('assets/fine-6.js'),
  ]
  const groups = groupFailures(results)
  expect(groups.map((g) => [g.message, g.frame, g.chunks])).toEqual([
    ['w is not a function', 'at vendor-recharts-AAA.js:1:2', ['assets/Costs-1.js', 'assets/Usage-2.js']],
    ['w is not a function', 'at vendor-blocknote-BBB.js:9:9', ['assets/Other-3.js']],
    ['x is undefined', 'at vendor-recharts-AAA.js:1:2', ['assets/Big-4.js']],
  ])
  const report = formatReport(outcome(results))
  expect(report).toContain('FAIL assets/Costs-1.js: w is not a function @ at vendor-recharts-AAA.js:1:2')
  expect(report).not.toContain('FAIL assets/index-5.js')
  expect(report).toContain('2/6 chunks ok')
  expect(firstStackLine('TypeError: boom\n   at a.js:1:1')).toBe('at a.js:1:1')
  expect(firstStackLine(undefined)).toBe('')
})

test('zero chunks, infrastructure errors and unimported chunks are exit 2, never a pass', () => {
  expect(exitCodeFor(outcome([]))).toBe(EXIT_INFRA)
  expect(exitCodeFor({ total: 3, results: [ok('a'), ok('b'), ok('c')], infraError: 'no Chrome' })).toBe(EXIT_INFRA)
  expect(exitCodeFor(outcome([ok('assets/a.js')], 2))).toBe(EXIT_INFRA)
  expect(formatReport(outcome([]))).toContain('infrastructure error')
  expect(formatReport({ total: 0, results: [], infraError: 'no Chrome' })).toContain('no Chrome')
  expect(exitCodeFor(outcome([ok('assets/a.js'), fail('assets/b.js', 'boom')]))).toBe(EXIT_FAILED)
})

test('discoverChunks walks assets recursively, JS only, sorted', () => {
  const dist = mkdtempSync(join(tmpdir(), 'chunk-sweep-test-'))
  try {
    mkdirSync(join(dist, 'assets/nested/deep'), { recursive: true })
    for (const f of ['assets/b.js', 'assets/a.js', 'assets/nested/deep/c.js', 'assets/style.css', 'assets/a.js.map', 'outside.js']) writeFileSync(join(dist, f), '')
    expect(discoverChunks(dist)).toEqual(['assets/a.js', 'assets/b.js', 'assets/nested/deep/c.js'])
    expect(discoverChunks(join(dist, 'missing'))).toEqual([])
  } finally {
    rmSync(dist, { recursive: true, force: true })
  }
})

/** Writes `assets/<name>` of exactly `bytes` bytes (the source padded with a trailing comment). */
const writeChunk = (dist: string, name: string, src: string, bytes = src.length) =>
  writeFileSync(join(dist, 'assets', name), src + '/'.repeat(Math.max(0, bytes - src.length)))
const withDist = (fn: (dist: string) => void) => {
  const dist = mkdtempSync(join(tmpdir(), 'chunk-sweep-test-'))
  try {
    mkdirSync(join(dist, 'assets'))
    fn(dist)
  } finally {
    rmSync(dist, { recursive: true, force: true })
  }
}
const ICON = 'import"./rt.js";import{t as e}from"./icon.js";export{e as default};'

test('staticImports lists ordered static imports and ignores dynamic ones', () => {
  expect(staticImports('import"./rt.js";import{t as e}from"./icon.js";import("./lazy.js")')).toEqual(['./rt.js', './icon.js'])
})

test('two tiny chunks with the same ordered import list collapse to one; order and content of the list matter', () =>
  withDist((dist) => {
    writeChunk(dist, 'i1.js', ICON)
    writeChunk(dist, 'i2.js', ICON)
    writeChunk(dist, 'swapped.js', 'import{t as e}from"./icon.js";import"./rt.js";export{e as default};')
    expect(selectRepresentatives(dist, discoverChunks(dist))).toEqual(['assets/i1.js', 'assets/swapped.js'])
  }))

test('a tiny chunk with a different import list is kept', () =>
  withDist((dist) => {
    writeChunk(dist, 'i1.js', ICON)
    writeChunk(dist, 'i2.js', ICON)
    writeChunk(dist, 'costs.js', 'import"./rt.js";import{n as a}from"./vendor-recharts.js";a();')
    writeChunk(dist, 'leaf.js', 'export default 1')
    expect(selectRepresentatives(dist, discoverChunks(dist))).toEqual(['assets/costs.js', 'assets/i1.js', 'assets/leaf.js'])
  }))

test('large chunks with the same import list are all kept, even next to a tiny one with that list', () =>
  withDist((dist) => {
    writeChunk(dist, 'a-route.js', ICON, TINY_CHUNK_BYTES + 100)
    writeChunk(dist, 'b-route.js', ICON, TINY_CHUNK_BYTES + 100)
    writeChunk(dist, 'c-tiny.js', ICON)
    writeChunk(dist, 'd-tiny.js', ICON)
    expect(selectRepresentatives(dist, discoverChunks(dist))).toEqual(['assets/a-route.js', 'assets/b-route.js', 'assets/c-tiny.js'])
  }))

test('the tiny threshold is exclusive: TINY_CHUNK_BYTES - 1 collapses, TINY_CHUNK_BYTES is always imported', () =>
  withDist((dist) => {
    writeChunk(dist, 'a1.js', ICON, TINY_CHUNK_BYTES - 1)
    writeChunk(dist, 'a2.js', ICON, TINY_CHUNK_BYTES - 1)
    writeChunk(dist, 'b1.js', ICON, TINY_CHUNK_BYTES)
    writeChunk(dist, 'b2.js', ICON, TINY_CHUNK_BYTES)
    expect(isTinyChunk(dist, 'assets/a1.js')).toBe(true)
    expect(isTinyChunk(dist, 'assets/b1.js')).toBe(false)
    expect(selectRepresentatives(dist, discoverChunks(dist))).toEqual(['assets/a1.js', 'assets/b1.js', 'assets/b2.js'])
  }))

test('the report says how many tiny leaf chunks were collapsed', () => {
  const o: SweepOutcome = { total: 3, discovered: 10, tiny: { total: 8, kept: 1 }, results: [ok('a'), ok('b'), ok('c')] }
  expect(formatReport(o)).toContain('3/3 chunks ok (10 in dist, 8 tiny leaf chunks collapsed to 1)')
  expect(formatReport({ ...o, tiny: undefined })).not.toContain('collapsed')
})
