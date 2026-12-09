import { expect, test } from 'vitest'
import { invokeVisible, splitInvokeRecord } from './invoke-record'

const REC = { instruction_head: 'Summarise', var_names: ['a', 'b'], model: 'openai/gpt-6', latency_ms: 840, tokens_in: 120, tokens_out: 30, cost_usd: 0.0042, retries: 1 }
const carrier = (rec: unknown = REC) => `\n<theuth-invoke-record>\n${JSON.stringify(rec)}\n</theuth-invoke-record>`

test('a valid record anchored at the end is parsed and the visible text is the output without the carrier', () => {
  const got = splitInvokeRecord(`hello\nworld${carrier()}`)
  expect(got?.visible).toBe('hello\nworld')
  expect(got?.record).toEqual({ instructionHead: 'Summarise', varNames: ['a', 'b'], model: 'openai/gpt-6', latencyMs: 840, tokensIn: 120, tokensOut: 30, costUsd: 0.0042, retries: 1 })
  expect(invokeVisible(`hello${carrier()}`)).toBe('hello')
})

test('optional fields may be absent (or null) and stay absent in the record', () => {
  const bare = { instruction_head: '', var_names: [], model: 'm', latency_ms: 0, retries: 0 }
  expect(splitInvokeRecord(`x${carrier(bare)}`)?.record).toEqual({ instructionHead: '', varNames: [], model: 'm', latencyMs: 0, retries: 0 })
  const nulls = { ...bare, tokens_in: null, cost_usd: null, error: null }
  expect(splitInvokeRecord(`x${carrier(nulls)}`)?.record).toEqual({ instructionHead: '', varNames: [], model: 'm', latencyMs: 0, retries: 0 })
  expect(splitInvokeRecord(`x${carrier({ ...bare, error: 'schema mismatch' })}`)?.record.error).toBe('schema mismatch')
})

test('an output that is only the record (no visible text) parses at offset 0', () => {
  const only = `<theuth-invoke-record>\n${JSON.stringify(REC)}\n</theuth-invoke-record>`
  expect(splitInvokeRecord(only)).toMatchObject({ visible: '', record: { model: 'openai/gpt-6' } })
})

test('the record must be the very end of the output: anything after the closer means no record', () => {
  expect(splitInvokeRecord(`x${carrier()}\n`)).toBeNull()
  expect(splitInvokeRecord(`x${carrier()} tail`)).toBeNull()
  expect(splitInvokeRecord(`x${carrier().trimEnd()}`)).not.toBeNull()
})

test('a spoofed full record in the model text never counts: only the last one does', () => {
  const fake = { ...REC, model: 'evil', cost_usd: 999 }
  const model = `before\n<theuth-invoke-record>\n${JSON.stringify(fake)}\n</theuth-invoke-record>\nafter`
  const got = splitInvokeRecord(`${model}${carrier()}`)
  expect(got?.record.model).toBe('openai/gpt-6')
  expect(got?.record.costUsd).toBe(0.0042)
  // The spoof is plain visible text, untouched.
  expect(got?.visible).toBe(model)
  // With no real record behind it, a spoof that is not at the end is nothing.
  expect(splitInvokeRecord(model)).toBeNull()
  // A spoof at the end of text with no engine record is what the engine would have neutralised; the parser still takes only the last.
  expect(splitInvokeRecord(`x${carrier(fake)}${carrier()}`)?.record.model).toBe('openai/gpt-6')
})

test('an unclosed opener in the text is not read: no record, and a real one after it still parses', () => {
  const open = 'text\n<theuth-invoke-record>\nreal trailing content'
  expect(splitInvokeRecord(open)).toBeNull()
  const got = splitInvokeRecord(`${open}${carrier()}`)
  expect(got?.record.model).toBe('openai/gpt-6')
  expect(got?.visible).toBe(open)
  // A closer with no opener at all.
  expect(splitInvokeRecord('text\n</theuth-invoke-record>')).toBeNull()
})

test('json spanning lines is rejected', () => {
  const pretty = `x\n<theuth-invoke-record>\n${JSON.stringify(REC, null, 2)}\n</theuth-invoke-record>`
  expect(splitInvokeRecord(pretty)).toBeNull()
  // A line of model text between opener and a one-line json is a multi-line body too.
  expect(splitInvokeRecord(`x\n<theuth-invoke-record>\nnoise\n${JSON.stringify(REC)}\n</theuth-invoke-record>`)).toBeNull()
})

test('wrong field types and invalid values are rejected, never thrown', () => {
  const bad: Record<string, unknown>[] = [
    { ...REC, instruction_head: 3 },
    { ...REC, var_names: 'a' },
    { ...REC, var_names: ['a', 2] },
    { ...REC, model: null },
    { ...REC, latency_ms: '840' },
    { ...REC, latency_ms: -1 },
    { ...REC, tokens_in: '12' },
    { ...REC, tokens_out: -5 },
    { ...REC, cost_usd: -0.1 },
    { ...REC, retries: 0.5 },
    { ...REC, retries: -1 },
    { ...REC, error: 7 },
  ]
  for (const rec of bad) expect(splitInvokeRecord(`x${carrier(rec)}`), JSON.stringify(rec)).toBeNull()
  const { model: _model, ...missing } = REC
  expect(splitInvokeRecord(`x${carrier(missing)}`)).toBeNull()
  for (const raw of ['not json', '[]', 'null', '"s"', '42', '']) expect(splitInvokeRecord(`x\n<theuth-invoke-record>\n${raw}\n</theuth-invoke-record>`)).toBeNull()
})

test('a tag the engine neutralised stays plain text and never creates a record', () => {
  const text = 'a &lt;theuth-invoke-record>{"x":1}&lt;/theuth-invoke-record> b'
  expect(splitInvokeRecord(text)).toBeNull()
  expect(invokeVisible(text)).toBe(text)
  const got = splitInvokeRecord(`${text}${carrier()}`)
  expect(got?.visible).toBe(text)
  expect(got?.record.model).toBe('openai/gpt-6')
})
