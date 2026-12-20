/** The `docs/*` splat as Fumadocs slugs: `/docs`, `/docs/` and `/docs/a/b/` drop their empty segments. */
export const docsSlugs = (splat: string | undefined) => (splat ?? '').split('/').filter(Boolean)
