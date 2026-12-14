import { useId } from 'react'
import { OfferCard } from '@/components/profiles/OfferCard'
import { useProfileOffers } from '@/components/profiles/queries'

/**
 * Settings › Profiles, on top: the profiles plugins and MCP servers suggest, newest first. Renders nothing (no header, no
 * gap) while there is no pending offer, or the engine cannot list them.
 */
export function SuggestedProfiles({ existing }: { existing: readonly string[] }) {
  const id = useId()
  const offers = useProfileOffers().data
  if (!offers?.length) return null
  return (
    <section aria-labelledby={id} className="flex min-w-0 flex-col gap-3">
      <div className="flex flex-col gap-1">
        <h3 id={id} className="text-sm font-semibold">
          Suggested profiles
        </h3>
        <p className="max-w-prose text-[13px] text-fg-secondary">A plugin or MCP server suggests these. Nothing changes until you accept one.</p>
      </div>
      <ul className="flex min-w-0 flex-col gap-3">
        {offers.map((offer) => (
          <li key={offer.id} className="min-w-0">
            <OfferCard offer={offer} existing={existing} />
          </li>
        ))}
      </ul>
    </section>
  )
}
