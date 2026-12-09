import { OfferCard } from '@/components/profiles/OfferCard'
import { useMemo } from 'react'
import { useProfileOffers, useProfiles } from '@/components/profiles/queries'

/**
 * The Inbox's pending profile offers. The engine has no attention kind for them, so the page merges this block at the
 * top of its list: one compact card per offer, from the same `profile_offers_list` query Settings › Profiles reads
 * (accept or dismiss in either place updates both). Refetched on mount, on window focus and every 30 s while mounted.
 */
export function Offers() {
  const offers = useProfileOffers({ live: true }).data
  const profiles = useProfiles().data
  const existing = useMemo(() => profiles?.map((p) => p.name) ?? [], [profiles])
  if (!offers?.length) return null
  return (
    <ul aria-label="Suggested profiles" className="flex max-h-[45vh] shrink-0 flex-col gap-2 overflow-y-auto border-b border-border-subtle p-3">
      {offers.map((offer) => (
        <li key={offer.id} className="min-w-0">
          <OfferCard offer={offer} existing={existing} compact />
        </li>
      ))}
    </ul>
  )
}
