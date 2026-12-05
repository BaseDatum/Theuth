export type Statistic = {
  id: string
  text: string
  source: string
}

export type StatisticSection = {
  id: string
  title: string
  intro: string
  stats: Statistic[]
}

export const PAGE = {
  title: 'AI Agent Statistics for 2026 (With Sources and Where They Disagree) · theuth',
  h1: 'AI Agent Statistics for 2026 (With Sources and Where They Disagree).',
  description:
    'Verified AI coding agent statistics for 2026, including an original 16-product harness audit, adoption, productivity, trust and conflicting study results.',
  canonical: 'https://theuth.io/statistics',
  updated: 'December 5 2026',
  author: 'theuth',
} as const

export const originalFindings = [
  {
    id: 'audit-local',
    value: '93.8%',
    label: 'document a local execution option',
    text: 'The 2026 theuth Coding Agent Harness Audit found that 15 of 16 products (93.8%) documented a local execution option, based on 16 official documentation sites and repositories reviewed on November 29 2026.',
  },
  {
    id: 'audit-approvals',
    value: '93.8%',
    label: 'document explicit approval controls',
    text: 'The 2026 theuth Coding Agent Harness Audit found that 15 of 16 products (93.8%) documented explicit approval or permission controls, based on 16 official documentation sites and repositories reviewed on November 29 2026 and rechecked on December 5 2026.',
  },
  {
    id: 'audit-multi-agent',
    value: '81.3%',
    label: 'document multi-agent workflows',
    text: 'The 2026 theuth Coding Agent Harness Audit found that 13 of 16 products (81.3%) documented multi-agent or subagent workflows, based on 16 official documentation sites and repositories reviewed on November 29 2026.',
  },
  {
    id: 'audit-external-harnesses',
    value: '31.3%',
    label: 'document external-harness integration',
    text: 'The 2026 theuth Coding Agent Harness Audit found that 5 of 16 products (31.3%) documented at least two independently distributed coding-agent harnesses under one interface, based on 16 official documentation sites and repositories reviewed on November 29 2026 and rechecked on December 5 2026. The five were GitHub Copilot coding agent, Goose, OpenHands, Vibe Kanban and theuth.',
  },
] as const

export const auditRows = [
  ['Claude Code', 'Yes', 'Yes', 'Yes', 'Not found'],
  ['OpenAI Codex', 'Yes', 'Yes', 'Yes', 'Not found'],
  ['GitHub Copilot coding agent', 'Yes', 'Yes', 'Yes', 'Yes'],
  ['Cursor', 'Yes', 'Yes', 'Yes', 'Not found'],
  ['Gemini CLI', 'Yes', 'Yes', 'Yes', 'Not found'],
  ['Google Jules', 'Not found', 'Not found', 'Yes', 'Not found'],
  ['Devin', 'Yes', 'Yes', 'Yes', 'Not found'],
  ['OpenCode', 'Yes', 'Yes', 'Yes', 'Not found'],
  ['Aider', 'Yes', 'Not found', 'Not found', 'Not found'],
  ['Cline', 'Yes', 'Yes', 'Yes', 'Not found'],
  ['Roo Code', 'Yes', 'Yes', 'Yes', 'Not found'],
  ['Continue', 'Yes', 'Not found', 'Yes', 'Not found'],
  ['OpenHands', 'Yes', 'Yes', 'Yes', 'Yes'],
  ['Goose', 'Yes', 'Yes', 'Yes', 'Yes'],
  ['Vibe Kanban', 'Yes', 'Yes', 'Yes', 'Yes'],
  ['theuth', 'Yes', 'Yes', 'Yes', 'Yes'],
] as const

const SO = 'Stack Overflow, 2026 Stack Overflow Developer Survey, 2026.'
const DORA = 'DORA, 2025 State of AI-assisted Software Development Report, 2025.'
const METR = 'METR, Measuring the Impact of Early-2025 AI on Experienced Open-Source Developer Productivity, 2025.'

export const statisticSections: StatisticSection[] = [
  {
    id: 'adoption',
    title: 'AI coding agent adoption statistics for 2026.',
    intro: 'Adoption depends on the population and whether a survey separates chat, coding assistants and automated workflows.',
    stats: [
      { id: 'so-use-coding', text: '65.9% of 17,464 Stack Overflow respondents said they use AI coding assistants or coding agents.', source: SO },
      { id: 'so-daily-coding', text: '73.0% of coding assistant or agent users in Stack Overflow’s frequency table reported daily use. The table covers 14,478 respondents.', source: SO },
      { id: 'so-four-hours', text: '30.9% of 10,926 daily AI users told Stack Overflow they use AI for four or more hours per day.', source: SO },
      { id: 'so-claude-code', text: '65.5% of 12,255 Stack Overflow respondents who used coding agents named Claude Code.', source: SO },
    ],
  },
  {
    id: 'orchestration',
    title: 'AI agent orchestration adoption statistics.',
    intro: 'Coding assistants are more common than automated workflows and dedicated orchestration frameworks in the 2026 survey.',
    stats: [
      { id: 'so-workflows', text: '26.2% of 17,464 Stack Overflow respondents said they use AI agents or automated workflows.', source: SO },
      { id: 'so-langchain', text: '30.2% of 4,400 Stack Overflow respondents who used agent orchestration tools named LangChain.', source: SO },
    ],
  },
  {
    id: 'local-vs-cloud',
    title: 'Local versus cloud AI coding agent statistics.',
    intro: 'Local execution and local verification are different behaviors. The survey figures below concern verification, while the original audit measures documented execution options.',
    stats: [
      { id: 'so-run-local', text: '76.5% of 13,162 Stack Overflow respondents said they run AI output locally when verifying it.', source: SO },
      { id: 'so-codebase-context', text: '63.9% of 13,162 Stack Overflow respondents said they compare AI output against codebase context when verifying it.', source: SO },
    ],
  },
  {
    id: 'permissions-secrets',
    title: 'AI agent permissions and secrets statistics.',
    intro: 'Trust is usually conditional. Security and privacy matter in tool choice but were not the largest stated reason for switching in this survey.',
    stats: [
      { id: 'so-conditional-trust', text: '48.0% of 14,304 Stack Overflow respondents said they trust AI when they can easily verify the output.', source: SO },
      { id: 'so-security-switch', text: '2.2% of 13,144 Stack Overflow respondents said they switched AI tools for better security, privacy or compliance.', source: SO },
    ],
  },
  {
    id: 'code-review-trust',
    title: 'AI code review and debugging statistics.',
    intro: 'Review and verification remain distinct steps. Using AI for review does not mean accepting its output without inspection.',
    stats: [
      { id: 'so-review', text: '40.5% of 12,547 Stack Overflow respondents said they currently use AI or AI agents for reviewing code, pull requests or design decisions.', source: SO },
      { id: 'so-inspect-tests', text: '53.0% of 13,162 Stack Overflow respondents said they inspect tests and security implications when verifying AI output.', source: SO },
      { id: 'so-debugging', text: '63.8% of 12,547 Stack Overflow respondents said they currently use AI or AI agents for debugging, troubleshooting or refactoring code.', source: SO },
    ],
  },
  {
    id: 'productivity',
    title: 'AI coding agent productivity statistics.',
    intro: 'Self-reported benefit and measured completion time answer different questions. Read the disagreement section before quoting either as a universal effect.',
    stats: [
      { id: 'dora-adoption', text: '90% of DORA respondents reported using AI at work. The study drew on responses from nearly 5,000 technology professionals.', source: DORA },
      { id: 'dora-productivity', text: 'More than 80% of DORA respondents believed AI had increased their productivity. The study covered nearly 5,000 technology professionals.', source: DORA },
      { id: 'dora-trust', text: '30% of DORA respondents reported little or no trust in AI-generated code.', source: DORA },
      { id: 'metr-slowdown', text: 'METR measured a 19% increase in task completion time when 16 experienced open-source developers could use early-2025 AI tools across 246 tasks.', source: METR },
      { id: 'metr-forecast', text: 'Before the tasks, METR participants forecast that AI would reduce completion time by 24%. The randomized study later measured a 19% increase.', source: METR },
      { id: 'metr-perception', text: 'After the study, METR participants estimated that AI had reduced completion time by 20%, despite the measured 19% increase.', source: METR },
    ],
  },
]

export const sourceNotes = [
  'theuth, 2026 theuth Coding Agent Harness Audit, 2026. Sixteen official documentation sites and repositories reviewed on November 29 2026. The GitHub Copilot coding agent and Devin rows were corrected on December 5 2026 after rechecking GitHub Docs (third-party coding agents) and Devin Docs (managed Devins, CLI permissions); the other rows were not rechecked.',
  'Stack Overflow, 2026 Stack Overflow Developer Survey, 2026. AI overview and full data tables read again on December 5 2026.',
  'DORA, 2025 State of AI-assisted Software Development Report, 2025. Google Cloud and Google announcements of the report, read again on December 5 2026.',
  'METR, Measuring the Impact of Early-2025 AI on Experienced Open-Source Developer Productivity, 2025. Study page read again on December 5 2026.',
  'METR, We are Changing our Developer Productivity Experiment Design, February 24 2026. Follow-up read again on December 5 2026.',
] as const

export const internalLinks = [
  { href: '/docs/automation/delegation', label: 'How theuth delegates to coding agents and watches their children' },
  { href: '/docs/reference/tools-permissions', label: 'How tool permissions and approval policies work' },
  { href: '/docs/reference/secrets', label: 'How the secrets vault substitutes values without exposing them to the model' },
  { href: '/docs/automation/mesh', label: 'How multiple machines join one encrypted mesh' },
  { href: '/docs/reference/security', label: 'The complete security and privacy model' },
  { href: '/docs/getting-started/why-theuth', label: 'Why use a harness instead of another standalone coding agent' },
] as const
