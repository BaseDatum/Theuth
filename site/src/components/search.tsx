import {
  SearchDialog,
  SearchDialogClose,
  SearchDialogContent,
  SearchDialogHeader,
  SearchDialogIcon,
  SearchDialogInput,
  SearchDialogList,
  SearchDialogOverlay,
  type SharedProps,
} from 'fumadocs-ui/components/dialog/search'
import { experimental_useSearch as useSearch } from 'fumadocs-core/search/client'
import { type AdvancedIndex, initAdvancedSearch, type SearchServer } from 'fumadocs-core/search/server'

/** The search database, built once per page load from the records at /api/search (routes/search.ts). No server. */
let db: Promise<SearchServer> | undefined
async function run(query: string) {
  db ??= fetch('/api/search')
    .then((r) => r.json() as Promise<AdvancedIndex[]>)
    .then((indexes) => initAdvancedSearch({ indexes, language: 'english', sort: { enabled: false } }))
  return (await db).search(query)
}

/** ⌘K / Ctrl+K dialog; heading-level results with breadcrumbs. */
export default function DocsSearchDialog(props: SharedProps) {
  const search = useSearch(run)

  return (
    <SearchDialog {...search} {...props}>
      <SearchDialogOverlay />
      <SearchDialogContent>
        <SearchDialogHeader>
          <SearchDialogIcon />
          <SearchDialogInput />
          <SearchDialogClose />
        </SearchDialogHeader>
        <SearchDialogList />
      </SearchDialogContent>
    </SearchDialog>
  )
}
