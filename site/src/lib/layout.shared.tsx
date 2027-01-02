import type { BaseLayoutProps } from 'fumadocs-ui/layouts/shared'
import { GITHUB_REPO_URL } from '../components/github'

export const SITE = 'https://theuth.io'

/** Navbar/sidebar chrome shared by every docs page: wordmark home link, Home, Docs, Statistics, and GitHub link. */
export const baseOptions: BaseLayoutProps = {
  nav: {
    title: <span className="font-display text-[22px] leading-none tracking-[0.04em]">theuth</span>,
    url: '/',
  },
  githubUrl: GITHUB_REPO_URL,
  links: [
    { text: 'Home', url: '/', active: 'url' },
    { text: 'Docs', url: '/docs', active: 'nested-url' },
    { text: 'Statistics', url: '/statistics', active: 'url' },
  ],
  // Theme follows the OS (styles.css tokens are `prefers-color-scheme` driven); no manual toggle anywhere on the site.
  themeSwitch: { enabled: false },
}
