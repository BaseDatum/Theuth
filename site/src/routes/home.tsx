import type { MetaFunction } from 'react-router'
import { App } from '../App'

export const meta: MetaFunction = () => [
  { title: 'theuth: your agents, your machines, your keys' },
  {
    name: 'description',
    content:
      'theuth directs any model and any coding agent on computers you own, end to end encrypted between them. It shares the work and keeps the keys.',
  },
  { tagName: 'link', rel: 'canonical', href: 'https://theuth.io/' },
  { property: 'og:type', content: 'website' },
  { property: 'og:title', content: 'theuth: your agents, your machines, your keys' },
  {
    property: 'og:description',
    content: 'One harness that directs any model and any coding agent on computers you own. It shares the work and keeps the keys.',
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
        'theuth directs models and coding agents on computers you own, connects your machines and keeps secret values out of model context.',
      applicationCategory: 'DeveloperApplication',
      operatingSystem: 'macOS, Windows, Linux, iOS, iPadOS',
      downloadUrl: 'https://theuth.io/#install',
      installUrl: 'https://theuth.io/docs/getting-started/installation',
      softwareHelp: 'https://theuth.io/docs',
      author: { '@id': 'https://theuth.io/#organization' },
      publisher: { '@id': 'https://theuth.io/#organization' },
      sameAs: ['https://github.com/BaseDatum/Theuth'],
      featureList: [
        'Briefs, steers and verifies Claude Code, Codex, OpenCode and omp as child agents',
        'Connects your machines, contacts and paired phone',
        'Stores secrets in an encrypted vault whose values are never shown to the model',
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
