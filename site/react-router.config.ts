import type { Config } from '@react-router/dev/config'
import { glob } from 'node:fs/promises'
import { createGetUrl, getSlugs } from 'fumadocs-core/source'

const getUrl = createGetUrl('/docs')

/**
 * SPA mode (no server at runtime) plus static HTML for every docs page. The relay serves `dist/` as plain files with
 * `index.html` as the fallback for unknown paths; `/docs/**` deep links land on real HTML. The homepage and
 * statistics article are also prerendered so crawlers receive the content without executing JavaScript.
 */
export default {
  appDirectory: 'src',
  ssr: false,
  async prerender() {
    const paths = ['/', '/statistics', '/api/search']
    for await (const entry of glob('**/*.mdx', { cwd: 'content/docs' })) paths.push(getUrl(getSlugs(entry)))
    return paths
  },
} satisfies Config
