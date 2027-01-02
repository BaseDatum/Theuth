/// <reference types="vite/client" />
declare module '*.webp' {
  const src: string
  export default src
}

declare const __APP_VERSION__: string
declare const __RELEASE_VERSION__: string
declare const __GITHUB_STARS__: number | null
declare const __UMAMI_WEBSITE_ID__: string
declare const __UMAMI_DOMAINS__: string

interface Window {
  umami?: {
    track: (name: string, data?: Record<string, string>) => void
  }
}
