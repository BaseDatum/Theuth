import type { MetaFunction } from 'react-router'
import { GitHubRepoLink, GitHubStarsBadge } from '../components/github'
import {
  PAGE,
  auditRows,
  internalLinks,
  originalFindings,
  sourceNotes,
  statisticSections,
  type Statistic,
} from '../data/statistics'

export const meta: MetaFunction = () => [
  { title: PAGE.title },
  { name: 'description', content: PAGE.description },
  { tagName: 'link', rel: 'canonical', href: PAGE.canonical },
  { name: 'robots', content: 'index,follow,max-image-preview:large' },
  { property: 'og:type', content: 'article' },
  { property: 'og:title', content: PAGE.title },
  { property: 'og:description', content: PAGE.description },
  { property: 'og:url', content: PAGE.canonical },
  { property: 'og:image', content: 'https://theuth.io/og.jpg' },
  { property: 'article:published_time', content: '2026-11-29' },
  { property: 'article:modified_time', content: '2026-12-05' },
  { name: 'twitter:card', content: 'summary' },
  { name: 'twitter:title', content: PAGE.title },
  { name: 'twitter:description', content: PAGE.description },
]

const structuredData = {
  '@context': 'https://schema.org',
  '@graph': [
    {
      '@type': 'Article',
      '@id': `${PAGE.canonical}#article`,
      headline: PAGE.h1,
      description: PAGE.description,
      datePublished: '2026-11-29',
      dateModified: '2026-12-05',
      mainEntityOfPage: PAGE.canonical,
      author: { '@type': 'Organization', name: 'theuth', url: 'https://theuth.io' },
      publisher: { '@type': 'Organization', name: 'theuth', url: 'https://theuth.io' },
      isAccessibleForFree: true,
      about: ['AI coding agents', 'developer productivity', 'agent orchestration', 'software development'],
      citation: [
        { '@type': 'CreativeWork', name: '2026 Stack Overflow Developer Survey', author: { '@type': 'Organization', name: 'Stack Overflow' } },
        { '@type': 'CreativeWork', name: '2025 State of AI-assisted Software Development Report', author: { '@type': 'Organization', name: 'DORA' } },
        { '@type': 'CreativeWork', name: 'Measuring the Impact of Early-2025 AI on Experienced Open-Source Developer Productivity', author: { '@type': 'Organization', name: 'METR' } },
        { '@type': 'CreativeWork', name: 'We are Changing our Developer Productivity Experiment Design', author: { '@type': 'Organization', name: 'METR' } },
      ],
    },
    {
      '@type': 'Dataset',
      '@id': `${PAGE.canonical}#harness-audit`,
      name: '2026 theuth Coding Agent Harness Audit',
      description: 'A reproducible review of four documented capabilities across 16 AI coding agents and harnesses.',
      creator: { '@type': 'Organization', name: 'theuth', url: 'https://theuth.io' },
      dateCreated: '2026-11-29',
      dateModified: '2026-12-05',
      temporalCoverage: '2026-11-29',
      measurementTechnique: 'Explicit observations from official product documentation and official repositories using fixed capability definitions.',
      variableMeasured: [
        'Local execution option documented',
        'Multi-agent or subagent workflow documented',
        'Approval or permission controls documented',
        'External coding-agent harness integration documented',
      ],
      isAccessibleForFree: true,
    },
  ],
}

const toc = [
  { id: 'key-takeaways', label: 'Key takeaways' },
  { id: 'original-harness-audit', label: 'Original harness audit' },
  ...statisticSections.map((section) => ({ id: section.id, label: section.title.replace(/\?$/, '') })),
  { id: 'where-studies-disagree', label: 'Where major studies disagree' },
  { id: 'methodology-sources', label: 'Methodology and sources' },
]

function StatList({ stats }: { stats: Statistic[] }) {
  return (
    <ol className="mt-8 grid gap-px border border-well bg-well">
      {stats.map((stat, index) => (
        <li key={stat.id} className="bg-page/85 p-6 backdrop-blur-[2px] md:p-7">
          <div className="grid gap-4 md:grid-cols-[3rem_1fr]">
            <span className="index">{String(index + 1).padStart(2, '0')}</span>
            <div>
              <p className="max-w-[48em] text-[16px] leading-relaxed text-fg">{stat.text}</p>
              <p className="mt-3 max-w-[60em] font-mono text-[12px] leading-relaxed text-fg-3">{stat.source}</p>
            </div>
          </div>
        </li>
      ))}
    </ol>
  )
}

export default function Statistics() {
  return (
    <>
      <a href="#main" className="skip-link btn btn-primary">Skip to content</a>
      <header className="sticky top-0 z-10 flex h-16 items-center justify-between border-b border-well/60 bg-page/80 px-6 backdrop-blur-sm md:px-10">
        <a href="/" className="nav-link display text-[26px]" aria-label="theuth home">theuth</a>
        <nav aria-label="Primary" className="flex items-center gap-3 text-[14px] text-fg-2 sm:gap-5">
          <a href="/statistics" className="nav-link text-fg max-sm:hidden" aria-current="page">statistics</a>
          <a href="/docs" className="nav-link">docs</a>
          <GitHubStarsBadge />
          <a href="/" className="btn max-sm:h-9! max-sm:px-3! text-[13px]">Install</a>
        </nav>
      </header>

      <main id="main">
        <article className="mx-auto max-w-[1400px] px-6 pt-16 pb-28 md:px-10 md:pt-24">
          <header className="max-w-[1120px] border-b border-well pb-14">
            <p className="index">RESEARCH / VERIFIED DECEMBER 5 2026</p>
            <h1 className="display mt-7 text-[clamp(48px,7.5vw,104px)]">{PAGE.h1}</h1>
            <p className="mt-8 max-w-[43em] text-[18px] leading-relaxed text-fg-2">
              Original documentation research and primary-sourced figures on adoption, productivity, trust and multi-agent work. Every number carries its sample and every disagreement stays visible.
            </p>
            <div className="mt-8 flex flex-wrap gap-x-7 gap-y-2 font-mono text-[13px] text-fg-3">
              <span>Author: {PAGE.author}</span>
              <span>Last updated {PAGE.updated}</span>
              <span>16 products audited</span>
              <span>19 atomic third-party figures</span>
            </div>
          </header>

          <section id="page-built" className="mt-10 grid gap-px border border-well bg-well md:grid-cols-[16rem_1fr]" aria-labelledby="page-built-title">
            <h2 id="page-built-title" className="bg-page/85 p-6 text-[20px] font-medium md:p-7">How this page was built and what changed.</h2>
            <div className="bg-page/85 p-6 text-[15px] leading-relaxed text-fg-2 md:p-7">
              <p>We reviewed official product documentation for the original audit and read every third-party figure in its primary study. Roundup-only claims were excluded. Third-party citations stay in plain text so this page does not leak outbound links.</p>
              <p className="mt-4 text-fg-3"><strong className="font-medium text-fg-2">Changelog:</strong> December 5 2026, reread all 19 third-party figures against the Stack Overflow, DORA and METR pages and found no changes. Corrected two audit rows: GitHub Copilot coding agent now documents Claude and Codex agents under one interface, and Devin documents approval controls in its CLI. Approvals moved from 14 to 15 of 16 and external harnesses from 4 to 5 of 16. Renamed the METR follow-up to its published title. November 29 2026, first edition.</p>
            </div>
          </section>

          <div className="mt-14 grid items-start gap-12 lg:grid-cols-[15rem_minmax(0,1fr)] lg:gap-14">
            <aside className="lg:sticky lg:top-24">
              <nav aria-label="On this page" className="border-t border-well pt-5">
                <p className="index">ON THIS PAGE.</p>
                <ol className="mt-5 space-y-3 text-[13px] leading-relaxed text-fg-3">
                  {toc.map((item) => (
                    <li key={item.id}><a href={`#${item.id}`} className="hover:text-fg">{item.label}</a></li>
                  ))}
                </ol>
              </nav>
            </aside>

            <div className="min-w-0">
              <section id="key-takeaways" aria-labelledby="key-takeaways-title">
                <p className="index">01 / ORIGINAL RESEARCH</p>
                <h2 id="key-takeaways-title" className="display mt-4 text-[clamp(42px,5vw,72px)]">Key takeaways.</h2>
                <p className="mt-5 max-w-[46em] text-[16px] leading-relaxed text-fg-2">The original findings come first because these are the numbers only this audit supplies. They describe documentation found on the dates checked, not market share or proof that an undocumented feature is absent.</p>
                <ol className="mt-9 grid gap-px border border-well bg-well md:grid-cols-2">
                  {originalFindings.map((finding) => (
                    <li key={finding.id} className="bg-page/85 p-7 backdrop-blur-[2px] md:p-8">
                      <p className="display text-[64px] text-fg">{finding.value}</p>
                      <p className="mt-2 text-[15px] font-medium text-fg-2">{finding.label}</p>
                      <p className="mt-5 text-[13px] leading-relaxed text-fg-3">{finding.text}</p>
                    </li>
                  ))}
                </ol>
              </section>

              <section id="original-harness-audit" className="mt-20" aria-labelledby="original-audit-title">
                <p className="index">02 / AUDIT EVIDENCE</p>
                <h2 id="original-audit-title" className="display mt-4 text-[clamp(40px,4.6vw,66px)]">What the 2026 coding agent harness audit measured.</h2>
                <p className="mt-5 max-w-[48em] text-[16px] leading-relaxed text-fg-2">The sample is 16 named products with public official documentation, including theuth. It is purposive rather than random. A cell says Yes only when an official page explicitly documents the capability. Not found means not found in the pages checked on November 29 2026. The GitHub Copilot coding agent and Devin rows were corrected on December 5 2026.</p>
                <div className="mt-8 overflow-x-auto border border-well bg-page/85">
                  <table className="w-full min-w-[820px] border-collapse text-left text-[13px]">
                    <caption className="p-5 text-left leading-relaxed text-fg-3">Multi-agent includes subagents or multiple sessions. External harnesses requires at least two independently distributed coding-agent products under one interface.</caption>
                    <thead className="border-y border-well font-mono text-[11px] tracking-[0.08em] text-fg-3 uppercase">
                      <tr>
                        <th scope="col" className="p-4 font-normal">Product</th>
                        <th scope="col" className="p-4 font-normal">Local</th>
                        <th scope="col" className="p-4 font-normal">Multi-agent</th>
                        <th scope="col" className="p-4 font-normal">Approvals</th>
                        <th scope="col" className="p-4 font-normal">External harnesses</th>
                      </tr>
                    </thead>
                    <tbody className="divide-y divide-well/60">
                      {auditRows.map((row) => (
                        <tr key={row[0]}>
                          <th scope="row" className="p-4 font-medium text-fg-2">{row[0]}</th>
                          {row.slice(1).map((value, index) => <td key={`${row[0]}-${index}`} className={value === 'Yes' ? 'p-4 text-fg' : 'p-4 text-fg-3'}>{value}</td>)}
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
                <p className="mt-5 max-w-[52em] text-[14px] leading-relaxed text-fg-3">Percentages use a denominator of 16 and round to one decimal place. This audit does not estimate adoption, revenue, security quality or market share.</p>
              </section>

              {statisticSections.map((section, sectionIndex) => (
                <section key={section.id} id={section.id} className="mt-20" aria-labelledby={`${section.id}-title`}>
                  <p className="index">{String(sectionIndex + 3).padStart(2, '0')} / PRIMARY SOURCES</p>
                  <h2 id={`${section.id}-title`} className="display mt-4 text-[clamp(40px,4.6vw,66px)]">{section.title}</h2>
                  <p className="mt-5 max-w-[48em] text-[16px] leading-relaxed text-fg-2">{section.intro}</p>
                  <StatList stats={section.stats} />
                </section>
              ))}

              <section id="where-studies-disagree" className="mt-20" aria-labelledby="disagreement-title">
                <p className="index">09 / CONFLICTING EVIDENCE</p>
                <h2 id="disagreement-title" className="display mt-4 text-[clamp(40px,4.6vw,66px)]">Where major studies disagree.</h2>
                <div className="mt-8 grid gap-px border border-well bg-well">
                  <section className="bg-page/85 p-7 md:p-8">
                    <h3 className="text-[21px] font-medium">Self-reported productivity is not task timing.</h3>
                    <p className="mt-4 text-[15px] leading-relaxed text-fg-2">DORA found that more than 80% of respondents believed AI improved their productivity. METR measured a 19% slowdown in its early-2025 randomized study. DORA asked a broad population about perceived effect across work. METR timed experienced open-source developers on familiar repositories with randomly assigned AI access. Neither result estimates the other quantity.</p>
                  </section>
                  <section className="bg-page/85 p-7 md:p-8">
                    <h3 className="text-[21px] font-medium">The same developers misjudged their own speedup.</h3>
                    <p className="mt-4 text-[15px] leading-relaxed text-fg-2">METR participants predicted a 24% time reduction before the tasks and estimated a 20% reduction afterward. The measured result was a 19% time increase. This is direct evidence for that study group, not a universal estimate for every developer, model or task.</p>
                  </section>
                  <section className="bg-page/85 p-7 md:p-8">
                    <h3 className="text-[21px] font-medium">The later METR result is not a clean reversal.</h3>
                    <p className="mt-4 text-[15px] leading-relaxed text-fg-2">METR’s 2026 follow-up reported raw estimates of an 18% speedup for returning participants and 4% for new recruits using later tools. Its confidence intervals included no effect. Participant and task selection plus unreliable time reporting for concurrent agents led METR to warn that the true effect remained uncertain. Treat the follow-up as weak evidence rather than a definitive new benchmark.</p>
                    <p className="mt-3 font-mono text-[12px] leading-relaxed text-fg-3">METR, We are Changing our Developer Productivity Experiment Design, February 24 2026.</p>
                  </section>
                  <section className="bg-page/85 p-7 md:p-8">
                    <h3 className="text-[21px] font-medium">Adoption rates measure different categories.</h3>
                    <p className="mt-4 text-[15px] leading-relaxed text-fg-2">Stack Overflow reports 65.9% using coding assistants or agents and 26.2% using agents or automated workflows. DORA reports 90% using AI at work. The first two figures separate tool categories inside one survey. DORA asks a broader question of a different population. Presenting them as one adoption trend would hide those definitions.</p>
                  </section>
                  <section className="bg-page/85 p-7 md:p-8">
                    <h3 className="text-[21px] font-medium">Trust questions have different thresholds.</h3>
                    <p className="mt-4 text-[15px] leading-relaxed text-fg-2">Stack Overflow’s largest trust group is conditional on easy verification. DORA reports 30% with little or no trust in generated code. One question asks when trust is acceptable and the other measures confidence in output quality. They can both be true at once.</p>
                  </section>
                </div>
              </section>

              <section id="methodology-sources" className="mt-20" aria-labelledby="methodology-title">
                <p className="index">10 / REPRODUCIBILITY</p>
                <h2 id="methodology-title" className="display mt-4 text-[clamp(40px,4.6vw,66px)]">Methodology and sources.</h2>
                <div className="mt-8 grid gap-px border border-well bg-well md:grid-cols-2">
                  <div className="bg-page/85 p-7">
                    <h3 className="text-[20px] font-medium">Original audit method.</h3>
                    <p className="mt-4 text-[14px] leading-relaxed text-fg-2">We reviewed 16 official documentation sites and repositories on November 29 2026 and rechecked two rows on December 5 2026. Every positive observation required explicit documentation. Every negative means not found in the checked pages, not proof of absence. The audit holds 64 capability observations, four for each of the 16 products.</p>
                  </div>
                  <div className="bg-page/85 p-7">
                    <h3 className="text-[20px] font-medium">Third-party standard.</h3>
                    <p className="mt-4 text-[14px] leading-relaxed text-fg-2">We included only figures read in the original survey, report or study and read again on December 5 2026. We excluded roundup-only claims and values hidden behind unreadable scripts. Survey denominators vary by question, so each atomic statistic carries its own denominator where the source supplies one.</p>
                  </div>
                </div>
                <ol className="mt-8 space-y-4 border-t border-well pt-7 text-[13px] leading-relaxed text-fg-3">
                  {sourceNotes.map((note) => <li key={note}>{note}</li>)}
                </ol>
                <div className="mt-10 border-t border-well pt-8">
                  <h3 className="text-[20px] font-medium">Read the implementation docs.</h3>
                  <ul className="mt-5 space-y-4">
                    {internalLinks.map((link) => (
                      <li key={link.href}><a href={link.href} className="docs-link">{link.label} →</a></li>
                    ))}
                  </ul>
                </div>
                <p className="mt-10 border-t border-well pt-7 text-[13px] leading-relaxed text-fg-3">Annual refresh rule: rerun the same audit definitions, replace every checked date, preserve the evergreen URL and log changed figures rather than silently rewriting history.</p>
              </section>
            </div>
          </div>
        </article>
      </main>

      <footer className="border-t border-well px-6 py-8 text-[13px] text-fg-3 md:px-10">
        <div className="mx-auto flex max-w-[1400px] flex-wrap items-center justify-between gap-4">
          <span>theuth research. Last updated {PAGE.updated}.</span>
          <div className="flex items-center gap-6">
            <GitHubRepoLink className="text-[13px] text-fg-3" />
            <a href="/docs" className="docs-link">Read the docs →</a>
          </div>
        </div>
      </footer>
      <script type="application/ld+json" dangerouslySetInnerHTML={{ __html: JSON.stringify(structuredData).replace(/</g, '\\u003c') }} />
    </>
  )
}
