// A long session's artifacts for the Artifacts card: tests (`artifactGroups.test.ts`, `ArtifactsCard.test.tsx`, the dash
// test) and the visual fixture (`artifacts-fixture.tsx`) share it.
import type { Artifact, Kind } from '@/rpc/bindings/method.artifact.output'

/** A fixed "now" (local time) so day buckets do not depend on when the tests run. */
export const FIXTURE_NOW = new Date(2026, 11, 5, 14, 30, 0).getTime()

/** The 50-version lineage of the fixture: its newest version is also the newest artifact of the session. */
export const LINEAGE = 'weekly-report.md'

const KINDS: Kind[] = ['markdown', 'html', 'csv', 'image', 'pdf', 'svg', 'text', 'app']

/**
 * `count` artifacts, oldest first by index and one every 7 minutes up to `now` (2,000 span nearly ten days). Every 40th
 * artifact, newest first, is a version of `LINEAGE` (50 of them for 2,000); the rest cycle through 1,300 names, so the
 * first 650 of those have a second version. Versions rise with creation time, as in a real session.
 */
export function makeArtifacts(count = 2000, now = FIXTURE_NOW, session = 's1'): Artifact[] {
  const out: Artifact[] = []
  const lineage = Math.ceil(count / 40)
  let lineageSeen = 0
  let other = 0
  for (let i = 0; i < count; i++) {
    const inLineage = (count - 1 - i) % 40 === 0
    let name: string
    let version: number
    if (inLineage) {
      name = LINEAGE
      version = ++lineageSeen
    } else {
      name = `doc-${other % 1300}.md`
      version = Math.floor(other / 1300) + 1
      other++
    }
    out.push({
      id: `a${i}`,
      session,
      call_id: `c${i}`,
      name,
      title: name.replace(/\.md$/, ''),
      kind: inLineage ? 'markdown' : KINDS[i % KINDS.length]!,
      mime: 'text/markdown',
      bytes: 1000 + i,
      version,
      path: `/${name}`,
      source: null,
      preview: null,
      pages: null,
      origin: null,
      project: null,
      created_at: Math.floor(now / 1000) - (count - 1 - i) * 420,
    })
  }
  if (lineageSeen !== lineage) throw new Error(`fixture lineage ${lineageSeen} != ${lineage}`)
  return out
}
