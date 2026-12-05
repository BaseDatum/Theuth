import type { MetaFunction } from 'react-router'
import { App } from '../App'

export const meta: MetaFunction = () => [
  { title: 'theuth: your agents, your machines, your keys' },
  {
    name: 'description',
    content:
      'theuth is an AI harness that does the work and runs your other coding agents, works across your machines together and keeps your keys at home.',
  },
  { tagName: 'link', rel: 'canonical', href: 'https://theuth.io/' },
  { property: 'og:type', content: 'website' },
  { property: 'og:title', content: 'theuth: your agents, your machines, your keys' },
  {
    property: 'og:description',
    content: 'One harness that briefs Claude Code, Codex, OpenCode, omp and Antigravity, runs across your machines together and keeps your keys at home.',
  },
  { property: 'og:image', content: 'https://theuth.io/og.jpg' },
  { property: 'og:url', content: 'https://theuth.io' },
  { name: 'twitter:card', content: 'summary' },
]

const HOME_JSON_LD = JSON.stringify({
  '@context': 'https://schema.org',
  '@graph': [
    {
      '@type': 'Organization',
      '@id': 'https://theuth.io/#organization',
      name: 'theuth',
      url: 'https://theuth.io/',
      logo: 'https://theuth.io/icon.svg',
      sameAs: ['https://github.com/BaseDatum/Theuth'],
    },
    {
      '@type': 'SoftwareApplication',
      '@id': 'https://theuth.io/#software',
      name: 'theuth',
      url: 'https://theuth.io/',
      description:
        'theuth is an AI harness that briefs, steers and verifies other coding agents, connects your machines, cloud nodes, contacts and paired phone, and keeps secret values out of model context.',
      applicationCategory: 'DeveloperApplication',
      operatingSystem: 'macOS, Windows, Linux, iOS and iPadOS (TestFlight beta)',
      downloadUrl: 'https://theuth.io/#install',
      installUrl: 'https://theuth.io/docs/getting-started/installation',
      softwareHelp: 'https://theuth.io/docs',
      author: { '@id': 'https://theuth.io/#organization' },
      publisher: { '@id': 'https://theuth.io/#organization' },
      sameAs: ['https://github.com/BaseDatum/Theuth'],
      featureList: [
        'Briefs, steers and verifies Claude Code, Codex, OpenCode, omp and Antigravity as child agents',
        'Runs routines, webhook events, notebooks, meetings, Decks, whiteboards and autoresearch studies',
        'Joins your machines, cloud nodes, sandbox VMs, contacts and paired phone into one encrypted mesh',
        'Reaches you in Slack, Signal, Telegram and WhatsApp',
        'Stores secrets in an encrypted vault whose values are never shown to the model',
        'Terminates TLS for public shares on your machine, so the sharing edge forwards ciphertext',
      ],
    },
  ],
}).replace(/</g, '\\u003c')

/** The whole marketing page is prerendered. WebGL starts in an effect and OS detection follows hydration. */
export default function Home() {
  return (
    <>
      <script type="application/ld+json" dangerouslySetInnerHTML={{ __html: HOME_JSON_LD }} />
      <App />
    </>
  )
}
