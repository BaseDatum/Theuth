import { readFileSync } from 'node:fs'
import { reactRouter } from '@react-router/dev/vite'
import tailwindcss from '@tailwindcss/vite'
import { fumadocsMdx } from 'fumadocs-mdx/vite'
import { defineConfig } from 'vite'

/** The product version: `just bump-version` keeps tauri.conf.json and Cargo.toml in lockstep. */
const { version } = JSON.parse(readFileSync(new URL('../crates/desktop/tauri.conf.json', import.meta.url), 'utf8')) as {
  version: string
}

/**
 * The latest published release from GitHub Releases, baked in at build time so the first paint links a real release;
 * at runtime the page refreshes from the GitHub Releases API. Offline, private-repo (404), or rate-limited builds
 * fall back to the product version in tauri.conf.json.
 */
const githubToken = process.env.GITHUB_TOKEN || process.env.GH_TOKEN
const githubHeaders = {
  Accept: 'application/vnd.github+json',
  'User-Agent': 'theuth-site-build',
  ...(githubToken ? { Authorization: `Bearer ${githubToken}` } : {}),
}
const [released, githubStars] = await Promise.all([
  fetch('https://api.github.com/repos/BaseDatum/Theuth/releases/latest', { headers: githubHeaders })
    .then((r) => (r.ok ? (r.json() as Promise<{ tag_name?: string }>) : null))
    .then((j) => j?.tag_name?.replace(/^v/, '') || version)
    .catch(() => version),
  fetch('https://api.github.com/repos/BaseDatum/Theuth', { headers: githubHeaders })
    .then((r) => (r.ok ? (r.json() as Promise<{ stargazers_count?: unknown }>) : null))
    .then((j) => (typeof j?.stargazers_count === 'number' ? j.stargazers_count : null))
    .catch(() => null),
])

const umamiWebsiteId = (process.env.VITE_UMAMI_WEBSITE_ID ?? '').trim()
const umamiDomains = (process.env.VITE_UMAMI_DOMAINS ?? 'theuth.io,www.theuth.io').trim()

export default defineConfig({
  define: {
    __APP_VERSION__: JSON.stringify(version),
    __RELEASE_VERSION__: JSON.stringify(released),
    __GITHUB_STARS__: JSON.stringify(githubStars),
    __UMAMI_WEBSITE_ID__: JSON.stringify(umamiWebsiteId),
    __UMAMI_DOMAINS__: JSON.stringify(umamiDomains),
  },
  // fumadocsMdx compiles content/docs (the `defineDocs` macro in src/lib/source.ts); reactRouter owns the
  // SPA + prerender build (react-router.config.ts) and React Fast Refresh.
  plugins: [fumadocsMdx(), tailwindcss(), reactRouter()],
  clearScreen: false,
  server: { port: 1430, strictPort: true },
  build: { target: 'safari15' },
})
