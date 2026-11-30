// Which harness runs a subagent, as a 14 px single-colour glyph in the lucide 24-unit grid (`ThetaGlyph` for theuth,
// line drawings for external harnesses), and its model as a compact label. Simplified marks drawn here, not brand logos.

import { Terminal } from 'lucide-react'
import type { ReactNode, SVGProps } from 'react'
import { ThetaGlyph } from '@/components/Mark'

type CoreHarnessKey = 'theuth' | 'omp' | 'claude' | 'opencode' | 'codex' | 'antigravity' | 'terminal'
export type HarnessKey = CoreHarnessKey | CatalogHarnessKey

/** Prefix → glyph, checked in order; `theuth` last so a harness merely named after it still matches its own prefix first. */
const PREFIXES: readonly [string, HarnessKey][] = [
  ['omp', 'omp'],
  ['claude', 'claude'],
  ['opencode', 'opencode'],
  ['codex', 'codex'],
  ['antigravity', 'antigravity'],
  ['agy', 'antigravity'],
  ['theuth', 'theuth'],
]

/**
 * The glyph for a subagent's harness: `agent` is the `agents.yaml` key (`null` / empty = theuth itself), or a watch-only
 * child's `ObservedMeta.source`. Case-insensitive prefix match, an `@node` suffix ignored — `claude-acp`, `opencode-v2`,
 * `omp@P50`, `omp_task`, `opencode_ext` all resolve; anything else is the generic terminal.
 */
export function harnessKey(agent: string | null | undefined): HarnessKey {
  const key = (agent ?? '').trim().toLowerCase().split('@')[0] ?? ''
  if (!key) return 'theuth'
  const exact = CATALOG_EXACT[key]
  if (exact) return exact
  for (const [prefix, harness] of PREFIXES) {
    if (prefix !== 'theuth' && key.startsWith(prefix)) return harness
  }
  const catalog = CATALOG_PREFIXES.find(([prefix]) => key.startsWith(prefix))?.[1]
  if (catalog) return catalog
  if (key.startsWith('theuth')) return 'theuth'
  return 'terminal'
}

type Glyph = (props: { className?: string; animate?: boolean }) => ReactNode

const line: SVGProps<SVGSVGElement> = {
  viewBox: '0 0 24 24',
  fill: 'none',
  stroke: 'currentColor',
  strokeWidth: 1.75,
  strokeLinecap: 'round',
  strokeLinejoin: 'round',
  'aria-hidden': true,
}

const GLYPHS: Record<CoreHarnessKey, Glyph> = {
  theuth: ({ className, animate }) => <ThetaGlyph animate={animate} className={className} />,
  terminal: ({ className }) => <Terminal className={className} strokeWidth={1.75} aria-hidden />,
  // A π: omp is oh-my-pi.
  omp: ({ className }) => (
    <svg {...line} className={className}>
      <path d="M5 7.5h14" />
      <path d="M9 7.5V18" />
      <path d="M15 7.5v8.5a2 2 0 0 0 2 2" />
    </svg>
  ),
  // A starburst: four strokes through the centre.
  claude: ({ className }) => (
    <svg {...line} className={className}>
      <path d="M12 3v18" />
      <path d="M3 12h18" />
      <path d="m5.6 5.6 12.8 12.8" />
      <path d="m18.4 5.6-12.8 12.8" />
    </svg>
  ),
  // Squared-off blocky "O": OpenCode's mark (4:5 proportions, hollow centre, sharp corners).
  opencode: ({ className }) => (
    <svg {...line} strokeWidth={3.5} strokeLinejoin="miter" className={className}>
      <rect x="6.25" y="4.5" width="11.5" height="15" />
    </svg>
  ),
  // A hexagon holding a prompt.
  codex: ({ className }) => (
    <svg {...line} className={className}>
      <path d="M12 2.5 20.5 7.25v9.5L12 21.5l-8.5-4.75v-9.5Z" />
      <path d="m8.5 9.5 2.5 2.5-2.5 2.5" />
      <path d="M13 14.5h3" />
    </svg>
  ),
  // An ascending orbital arch: antigravity / agy.
  antigravity: ({ className }) => (
    <svg {...line} className={className}>
      <path d="M4.5 18.5 12 4.5l7.5 14" />
      <path d="M7.5 15c2.8-2.2 6.2-2.2 9 0" />
    </svg>
  ),
}

// ---------------------------------------------------------------------------
// ACP registry catalog harnesses (self-contained block; OpenCode stays above)
// ---------------------------------------------------------------------------

type CatalogHarnessKey =
  | 'agoragentic'
  | 'amp'
  | 'auggie'
  | 'autohand'
  | 'bob'
  | 'cline'
  | 'codebuddy'
  | 'cortex'
  | 'corust'
  | 'crow'
  | 'cursor'
  | 'deepagents'
  | 'devin'
  | 'dimcode'
  | 'dirac'
  | 'factory'
  | 'fast-agent'
  | 'gemini'
  | 'github-copilot'
  | 'glm'
  | 'goose'
  | 'grok'
  | 'harn'
  | 'junie'
  | 'kilo'
  | 'kimchi'
  | 'kimi'
  | 'kiro'
  | 'minimax'
  | 'minion'
  | 'mistral'
  | 'muse'
  | 'nova'
  | 'pi'
  | 'poolside'
  | 'qoder'
  | 'qwen'
  | 'sigit'
  | 'stakpak'
  | 'vtcode'

const CATALOG_EXACT: Readonly<Record<string, HarnessKey>> = {
  pi: 'pi',
}

const CATALOG_PREFIXES: readonly [string, HarnessKey][] = [
  ['agoragentic', 'agoragentic'],
  ['amp', 'amp'],
  ['auggie', 'auggie'],
  ['augment', 'auggie'],
  ['autohand', 'autohand'],
  ['bob', 'bob'],
  ['ibm-bob', 'bob'],
  ['cline', 'cline'],
  ['codebuddy', 'codebuddy'],
  ['copilot', 'github-copilot'],
  ['cortex', 'cortex'],
  ['corust', 'corust'],
  ['crow', 'crow'],
  ['cursor', 'cursor'],
  ['deepagents', 'deepagents'],
  ['deep-agents', 'deepagents'],
  ['devin', 'devin'],
  ['dimcode', 'dimcode'],
  ['dirac', 'dirac'],
  ['droid', 'factory'],
  ['factory', 'factory'],
  ['fast-agent', 'fast-agent'],
  ['fast_agent', 'fast-agent'],
  ['gemini', 'gemini'],
  ['github-copilot', 'github-copilot'],
  ['glm', 'glm'],
  ['goose', 'goose'],
  ['grok', 'grok'],
  ['harn', 'harn'],
  ['junie', 'junie'],
  ['kilo', 'kilo'],
  ['kimchi', 'kimchi'],
  ['kimi', 'kimi'],
  ['kiro', 'kiro'],
  ['minimax', 'minimax'],
  ['minion', 'minion'],
  ['mistral', 'mistral'],
  ['vibe', 'mistral'],
  ['muse', 'muse'],
  ['nova', 'nova'],
  ['oh-my-pi', 'omp'],
  ['oh_my_pi', 'omp'],
  ['pi-', 'pi'],
  ['pi_', 'pi'],
  ['poolside', 'poolside'],
  ['qoder', 'qoder'],
  ['qwen', 'qwen'],
  ['sigit', 'sigit'],
  ['stakpak', 'stakpak'],
  ['vtcode', 'vtcode'],
  ['vt-code', 'vtcode'],
]

/** Initial-letter monogram in a rounded square, drawn in pure vector strokes for harnesses without a well-known logo. */
function monogram(paths: readonly string[]): Glyph {
  return ({ className }) => (
    <svg {...line} className={className}>
      <rect x="3" y="3" width="18" height="18" rx="4" />
      {paths.map((d) => (
        <path key={d} d={d} />
      ))}
    </svg>
  )
}

const LETTER = {
  A: ['M8.5 16.5 12 7.5l3.5 9', 'M9.7 13.8h4.6'],
  B: ['M9 7.5v9h4a2.25 2.25 0 0 0 0-4.5H9', 'M9 7.5h3.5a2.25 2.25 0 0 1 0 4.5'],
  C: ['M15.2 9.2a4.2 4.2 0 1 0 0 5.6'],
  D: ['M8.5 7.5v9H11a4.5 4.5 0 0 0 0-9H8.5'],
  F: ['M15 7.5H9v9', 'M9 12h4.8'],
  H: ['M9 7.5v9', 'M15 7.5v9', 'M9 12h6'],
  J: ['M14.5 7.5v6a2.8 2.8 0 0 1-5.3 1.3'],
  K: ['M9 7.5v9', 'M15 7.5 9 12.5', 'm11 11 4.2 5.5'],
  M: ['M8 16.5v-9l4 5.5 4-5.5v9'],
  N: ['M8.8 16.5v-9l6.4 9v-9'],
  P: ['M9 16.5v-9h3.8a2.5 2.5 0 0 1 0 5H9'],
  Q: ['M12 7.5a4.5 4.5 0 1 0 0 9 4.5 4.5 0 0 0 0-9Z', 'm13.8 14 2.2 2.5'],
  S: ['M15 9.2c-.6-1.1-1.6-1.7-3-1.7-1.8 0-3 1-3 2.2 0 1.4 1.3 1.9 3 2.3 1.7.4 3 .9 3 2.3 0 1.3-1.2 2.2-3 2.2-1.4 0-2.5-.6-3.1-1.7'],
  V: ['M8.5 7.5 12 16.5l3.5-9'],
} as const

const CATALOG_GLYPHS: Record<CatalogHarnessKey, Glyph> = {
  // --- Real-logo marks ---
  // Google Gemini four-point sparkle.
  gemini: ({ className }) => (
    <svg {...line} className={className}>
      <path d="M12 2.5C13.3 8.1 15.9 10.7 21.5 12c-5.6 1.3-8.2 3.9-9.5 9.5-1.3-5.6-3.9-8.2-9.5-9.5 5.6-1.3 8.2-3.9 9.5-9.5Z" />
    </svg>
  ),
  // Cursor isometric cube with front cursor facet.
  cursor: ({ className }) => (
    <svg {...line} className={className}>
      <path d="M12 2.5 20 7v10l-8 4.5L4 17V7Z" />
      <path d="M4 7h16l-8 14.5" />
      <path d="M4 7l8 5v9.5" />
    </svg>
  ),
  // GitHub Copilot visor goggles.
  'github-copilot': ({ className }) => (
    <svg {...line} className={className}>
      <path d="M5.5 10.5a6.5 6.5 0 0 1 13 0" />
      <rect x="3.5" y="10.5" width="17" height="8.5" rx="4" />
      <path d="M9.5 13.5v2.5" />
      <path d="M14.5 13.5v2.5" />
    </svg>
  ),
  // Mistral stepped pixel M.
  mistral: ({ className }) => (
    <svg {...line} className={className}>
      <path d="M4 18.5V5.5h3.5v3.5h3v3.5h3V9h3V5.5H20v13" />
      <path d="M10.5 16h3" />
    </svg>
  ),
  // xAI Grok slashed orbital ring.
  grok: ({ className }) => (
    <svg {...line} className={className}>
      <path d="M18.5 8.25a7.5 7.5 0 1 1-2.75-2.75" />
      <path d="M4.5 19.5 19.5 4.5" />
    </svg>
  ),
  // Snowflake six-point crystal (Cortex Code).
  cortex: ({ className }) => (
    <svg {...line} className={className}>
      <path d="M12 3v18" />
      <path d="m4.2 7.5 15.6 9" />
      <path d="M19.8 7.5 4.2 16.5" />
      <path d="m9.5 5 2.5 2.5L14.5 5" />
      <path d="m9.5 19 2.5-2.5 2.5 2.5" />
    </svg>
  ),
  // Meta infinity loop (Muse Code).
  muse: ({ className }) => (
    <svg {...line} className={className}>
      <path d="M6.8 16.5c-2.3 0-3.8-2-3.8-4.5s1.5-4.5 3.8-4.5c2.2 0 3.7 2.2 5.2 4.5 1.5 2.3 3 4.5 5.2 4.5 2.3 0 3.8-2 3.8-4.5s-1.5-4.5-3.8-4.5c-2.2 0-3.7 2.2-5.2 4.5-1.5 2.3-3 4.5-5.2 4.5Z" />
    </svg>
  ),
  // AWS Kiro ghost mark.
  kiro: ({ className }) => (
    <svg {...line} className={className}>
      <path d="M5.5 19.5V11a6.5 6.5 0 0 1 13 0v8.5l-3.25-2.3-3.25 2.3-3.25-2.3L5.5 19.5Z" />
      <path d="M9.75 10v2" />
      <path d="M14.25 10v2" />
    </svg>
  ),
  // Block goose silhouette.
  goose: ({ className }) => (
    <svg {...line} className={className}>
      <path d="M4 7.5 7.5 6.5a2.2 2.2 0 0 1 2.8 2.1v4.4h3.2c2.8 0 5 1 6.5 2.5-1.5 2-4 3-7.5 3H10a3.5 3.5 0 0 1-3.2-4.9l1.4-3.1Z" />
    </svg>
  ),
  // Cline robot head with vertical visor eyes.
  cline: ({ className }) => (
    <svg {...line} className={className}>
      <path d="M12 3.5v3" />
      <rect x="4.5" y="6.5" width="15" height="13" rx="3.5" />
      <path d="M9.5 11.5v3" />
      <path d="M14.5 11.5v3" />
    </svg>
  ),
  // Alibaba Qwen six-point geometric star.
  qwen: ({ className }) => (
    <svg {...line} className={className}>
      <path d="M12 3 19.8 16.5H4.2Z" />
      <path d="M12 21 4.2 7.5h15.6Z" />
    </svg>
  ),
  // Moonshot AI Kimi: bold K with upper-right sparkle.
  kimi: ({ className }) => (
    <svg {...line} className={className}>
      <path d="M6 5v14" />
      <path d="M14.5 5 6 12.5" />
      <path d="m9 10 7.5 9" />
      <path d="M18.5 4.5v3" />
      <path d="M17 6h3" />
    </svg>
  ),
  // pi ACP coding agent: ringed π (distinct from omp's open π).
  pi: ({ className }) => (
    <svg {...line} className={className}>
      <circle cx="12" cy="12" r="9" />
      <path d="M7.5 9.5h9" />
      <path d="M10 9.5v6.5" />
      <path d="M14 9.5v5a1.5 1.5 0 0 0 1.5 1.5" />
    </svg>
  ),
  // LangChain DeepAgents interlocking chain links.
  deepagents: ({ className }) => (
    <svg {...line} className={className}>
      <path d="M10 14a4 4 0 0 0 5.7 0l3.3-3.3a4 4 0 0 0-5.7-5.7L11.5 6.8" />
      <path d="M14 10a4 4 0 0 0-5.7 0L5 13.3a4 4 0 0 0 5.7 5.7l1.8-1.8" />
    </svg>
  ),
  // Factory Droid radial hub.
  factory: ({ className }) => (
    <svg {...line} className={className}>
      <circle cx="12" cy="12" r="3.5" />
      <path d="M12 3v3" />
      <path d="M12 18v3" />
      <path d="M3 12h3" />
      <path d="M18 12h3" />
      <path d="m5.6 5.6 2.1 2.1" />
      <path d="m16.3 16.3 2.1 2.1" />
      <path d="m18.4 5.6-2.1 2.1" />
      <path d="m7.7 16.3-2.1 2.1" />
    </svg>
  ),
  // MiniMax five-bar wave M.
  minimax: ({ className }) => (
    <svg {...line} className={className}>
      <path d="M4 16v-6" />
      <path d="M8 18V6" />
      <path d="M12 15V9" />
      <path d="M16 18V6" />
      <path d="M20 16v-6" />
    </svg>
  ),
  // Z.AI / Zhipu GLM barred Z.
  glm: ({ className }) => (
    <svg {...line} className={className}>
      <path d="M5.5 6h13L5.5 18h13" />
      <path d="M9.5 12h5" />
    </svg>
  ),
  // Amp lightning bolt mark.
  amp: ({ className }) => (
    <svg {...line} className={className}>
      <path d="M13.5 3 5.5 13.5H12L10.5 21l8-10.5H12Z" />
    </svg>
  ),

  // --- Rounded-square initial monograms (no confirmed vector logo shape) ---
  agoragentic: monogram(LETTER.A),
  auggie: monogram(LETTER.A),
  autohand: monogram(LETTER.A),
  bob: monogram(LETTER.B),
  codebuddy: monogram(LETTER.C),
  corust: monogram(LETTER.C),
  crow: monogram(LETTER.C),
  devin: monogram(LETTER.D),
  dimcode: monogram(LETTER.D),
  dirac: monogram(LETTER.D),
  'fast-agent': monogram(LETTER.F),
  harn: monogram(LETTER.H),
  junie: monogram(LETTER.J),
  kilo: monogram(LETTER.K),
  kimchi: monogram(LETTER.K),
  minion: monogram(LETTER.M),
  nova: monogram(LETTER.N),
  poolside: monogram(LETTER.P),
  qoder: monogram(LETTER.Q),
  sigit: monogram(LETTER.S),
  stakpak: monogram(LETTER.S),
  vtcode: monogram(LETTER.V),
}

const ALL_GLYPHS: Record<HarnessKey, Glyph> = { ...GLYPHS, ...CATALOG_GLYPHS }

/** The harness glyph of `agent` (see `harnessKey`). `animate` runs theuth's own eclipse pulse; external harness marks stay static. */
export function HarnessGlyph({
  agent,
  className,
  animate = false,
}: {
  agent: string | null | undefined
  className?: string
  animate?: boolean
}) {
  const Glyph = ALL_GLYPHS[harnessKey(agent)]
  return <Glyph className={className} animate={animate} />
}

/**
 * A model id as a short label: no provider path, no date or `-latest` suffix, `claude-` dropped, `5-5`-style versions
 * dotted, `deepseek` → `ds`, lower case. `anthropic/claude-opus-5-5` → `opus-5.5`,
 * `rwx/deepseek-ai/DeepSeek-V4.1-Flash` → `ds-v4.1-flash`; empty stays empty.
 */
export function shortModel(model: string | null | undefined): string {
  let m = (model ?? '').trim().toLowerCase()
  m = m.slice(m.lastIndexOf('/') + 1).split('@')[0] ?? ''
  m = m
    .replace(/-(\d{8}|\d{4}-\d{2}-\d{2}|latest)$/, '')
    .replace(/^claude-/, '')
    .replace(/^deepseek/, 'ds')
    .replace(/(^|-)(\d+)-(\d)(?=$|-)/g, '$1$2.$3')
  return m
}
