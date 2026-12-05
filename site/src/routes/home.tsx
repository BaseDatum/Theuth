import type { MetaFunction } from 'react-router'
import { App } from '../App'

export const meta: MetaFunction = () => [
  { title: 'theuth: it keeps working when you stop' },
  {
    name: 'description',
    content: 'Give theuth a goal in the evening and step away. It works on your own computer, checks its work and asks when it needs you. Wake up to a report.',
  },
  { tagName: 'link', rel: 'canonical', href: 'https://theuth.io/' },
  { property: 'og:type', content: 'website' },
  { property: 'og:title', content: 'theuth: it keeps working when you stop' },
  {
    property: 'og:description',
    content: 'A personal AI for people with more to do than hours. Hand it a goal at night, answer its questions from your phone and wake up to work that is done.',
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
        'theuth is a personal AI for one-person organisations and anyone with more to do than hours.',
      applicationCategory: 'ProductivityApplication',
      operatingSystem: 'macOS, Windows, Linux, iOS and iPadOS (TestFlight beta)',
      downloadUrl: 'https://theuth.io/#download',
      installUrl: 'https://theuth.io/docs/getting-started/installation',
      softwareHelp: 'https://theuth.io/docs',
      author: { '@id': 'https://theuth.io/#organization' },
      publisher: { '@id': 'https://theuth.io/#organization' },
      sameAs: ['https://github.com/BaseDatum/Theuth'],
      featureList: [
        'Works towards a goal you give it in plain words, on your own computer, while you step away',
        'Keeps only the changes it can show are better and takes back the rest with a note on why',
        'Asks before anything you marked as yours to decide',
        'Answers from the iPhone and iPad app or from Slack, Signal, Telegram and WhatsApp',
        'Stores passwords and keys in an encrypted vault whose values are never shown to the AI model',
      ],
    },
  ],
}).replace(/</g, '\\u003c')

/** The whole marketing page is prerendered. OS detection and the release lookup follow hydration. */
export default function Home() {
  return (
    <>
      <script type="application/ld+json" dangerouslySetInnerHTML={{ __html: HOME_JSON_LD }} />
      <App />
    </>
  )
}
