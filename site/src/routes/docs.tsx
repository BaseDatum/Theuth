import type { InferPageType } from 'fumadocs-core/source'
import { DocsLayout } from 'fumadocs-ui/layouts/docs'
import { DocsBody, DocsDescription, DocsPage, DocsTitle } from 'fumadocs-ui/layouts/docs/page'
import { use } from 'react'
import { type ClientLoaderFunctionArgs, type LoaderFunctionArgs, type MetaFunction, useParams } from 'react-router'
import { mdxComponents } from '../components/mdx'
import { NotFound } from '../components/not-found'
import { SITE, baseOptions } from '../lib/layout.shared'
import { source } from '../lib/source'

type Page = InferPageType<typeof source>

/** `/docs/a/b/` and `/docs/a/b` are the same page; the relay redirects directory URLs to the slash form. */
const pageFor = (splat: string | undefined) => source.getPage((splat ?? '').split('/').filter(Boolean))

export const meta: MetaFunction = ({ params }) => {
  const page = pageFor(params['*'])
  if (!page) return [{ title: 'Not found · theuth docs' }, { name: 'robots', content: 'noindex' }]
  const title = page.slugs.length === 0 ? 'theuth docs' : `${page.data.title} · theuth docs`
  const url = SITE + page.url
  return [
    { title },
    { name: 'description', content: page.data.description },
    { tagName: 'link', rel: 'canonical', href: url },
    { property: 'og:type', content: 'article' },
    { property: 'og:title', content: title },
    { property: 'og:description', content: page.data.description },
    { property: 'og:url', content: url },
    { property: 'og:image', content: `${SITE}/og.jpg` },
    { name: 'twitter:card', content: 'summary' },
  ]
}

/**
 * Both loaders only warm the page's body chunk so render never suspends: at prerender the HTML carries the article
 * inline (a suspended boundary would be streamed as a hidden segment); on client navigation RR awaits `clientLoader`
 * and never fetches `.data` files, which the plain static server could not answer for unknown pages anyway.
 */
export async function loader({ params }: LoaderFunctionArgs) {
  await pageFor(params['*'])?.data.preload()
  return null
}
export async function clientLoader({ params }: ClientLoaderFunctionArgs) {
  await pageFor(params['*'])?.data.preload()
  return null
}

export default function Docs() {
  const page = pageFor(useParams()['*'])
  return (
    <DocsLayout {...baseOptions} tree={source.pageTree}>
      {page ? <Content page={page} /> : <NotFound />}
    </DocsLayout>
  )
}

const BUYER_FAQ = [
  {
    question: 'What is theuth?',
    answer:
      'theuth is an AI harness that runs on your machines. It works with models and coding agents, delegates tasks and checks results before reporting back.',
  },
  {
    question: 'Is theuth a replacement for Claude Code, Codex or OpenCode?',
    answer:
      'No. Those are coding agents. theuth is the orchestration layer that can run them as children, steer them and verify their diffs. Use the coding agent that fits the task.',
  },
  {
    question: 'Can theuth run several coding agents?',
    answer:
      'Yes. With communication enabled and each external harness configured over ACP, theuth can spawn native children and external coding agents, message running children and receive their final reports.',
  },
  {
    question: 'Does theuth support local models?',
    answer:
      'Yes. It can use local model servers and hosted providers. Prompts go to whichever provider you configure.',
  },
  {
    question: 'How does theuth handle secrets?',
    answer:
      'Secret values are encrypted at rest and substituted into approved tool calls at execution time. The model sees secret names and placeholders, not values.',
  },
  {
    question: 'What can the sharing edge see?',
    answer:
      'The edge sees visitor IP addresses, hostnames, byte counts and timing. Its connection log keeps visitor IPs for 30 days by default. TLS for public shares terminates on your machine.',
  },
  {
    question: 'What can the sharing domain operator do?',
    answer:
      'Whoever operates the sharing domain can mint a certificate for any name under it. That would be visible in Certificate Transparency. Run your own edge if that residual risk matters.',
  },
  {
    question: 'Does theuth support custom domains for public shares?',
    answer: 'Custom domains for public shares are not built. The sharing edge uses its own domain names.',
  },
  {
    question: 'Is the theuth iPhone app on TestFlight?',
    answer:
      "Yes. The iPhone and iPad app is open on TestFlight at https://testflight.apple.com/join/6YFRTrNH. Open the link on your iPhone or iPad with Apple's TestFlight app from the App Store installed to join the external test group; Apple handles sign-up and the group may fill up. You can also pair a phone or browser through the web app.",
  },
  {
    question: 'How is theuth different from a cloud coding sandbox?',
    answer:
      "Cloud sandboxes execute in a provider's environment. theuth runs its engine on your machines and can also create local Linux sandbox VMs. It is not a hosted cloud sandbox.",
  },
  {
    question: 'Can theuth use MCP?',
    answer:
      'theuth loads local and remote MCP servers, gates their tools by risk and can expose its own tools as an MCP server.',
  },
  {
    question: 'What leaves your machine when you use theuth?',
    answer:
      'Prompts and context go to the model provider you configure. Web requests reach the sites you use. Published shares and contact messages leave by choice. Replication between paired machines is encrypted in transit.',
  },
]

function structuredData(page: Page) {
  const url = SITE + page.url
  const breadcrumbs = [
    { name: 'theuth', item: `${SITE}/` },
    { name: 'Docs', item: `${SITE}/docs` },
  ]
  if (page.slugs.length > 1) {
    const section = page.slugs[0] ?? ''
    const name = section
      .split('-')
      .map((part) => part.charAt(0).toUpperCase() + part.slice(1))
      .join(' ')
    breadcrumbs.push({ name, item: `${SITE}/docs/${section}` })
  }
  if (page.slugs.length > 0) breadcrumbs.push({ name: page.data.title, item: url })

  const graph: Record<string, unknown>[] = [
    {
      '@type': 'TechArticle',
      '@id': `${url}#article`,
      headline: page.data.title,
      description: page.data.description,
      url,
      mainEntityOfPage: url,
      inLanguage: 'en',
      author: { '@type': 'Organization', name: 'theuth', url: `${SITE}/` },
      publisher: { '@type': 'Organization', name: 'theuth', url: `${SITE}/` },
      about: { '@type': 'SoftwareApplication', name: 'theuth', url: `${SITE}/` },
    },
    {
      '@type': 'BreadcrumbList',
      '@id': `${url}#breadcrumb`,
      itemListElement: breadcrumbs.map((entry, index) => ({
        '@type': 'ListItem',
        position: index + 1,
        name: entry.name,
        item: entry.item,
      })),
    },
  ]
  if (page.url === '/docs/getting-started/why-theuth') {
    graph.push({
      '@type': 'FAQPage',
      '@id': `${url}#faq`,
      mainEntity: BUYER_FAQ.map((entry) => ({
        '@type': 'Question',
        name: entry.question,
        acceptedAnswer: { '@type': 'Answer', text: entry.answer },
      })),
    })
  }
  return JSON.stringify({ '@context': 'https://schema.org', '@graph': graph }).replace(/</g, '\\u003c')
}

function Content({ page }: { page: Page }) {
  // Preloaded by the loaders; `load()` is memoised and status-tracked, so `use` unwraps without suspending.
  const { toc } = use(page.data.load())
  const Mdx = page.data.body
  return (
    <>
      <script type="application/ld+json" dangerouslySetInnerHTML={{ __html: structuredData(page) }} />
      <DocsPage toc={toc}>
        <DocsTitle>{page.data.title}</DocsTitle>
        <DocsDescription>{page.data.description}</DocsDescription>
        <DocsBody>
          <Mdx components={mdxComponents} />
        </DocsBody>
      </DocsPage>
    </>
  )
}
