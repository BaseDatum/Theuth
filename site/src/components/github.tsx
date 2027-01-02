import { useEffect, useState } from "react";

export const GITHUB_REPO_URL = "https://github.com/BaseDatum/Theuth";
const GITHUB_REPO_API = "https://api.github.com/repos/BaseDatum/Theuth";

let cachedStars: number | null | undefined;
let inflightStars: Promise<number | null> | null = null;

function formatStars(count: number): string {
  if (count >= 1000) {
    return `${(count / 1000).toFixed(1).replace(/\.0$/, "")}k`;
  }
  return String(count);
}

function fetchStars(): Promise<number | null> {
  if (cachedStars !== undefined) return Promise.resolve(cachedStars);
  inflightStars ??= fetch(GITHUB_REPO_API, {
    headers: { Accept: "application/vnd.github+json" },
  })
    .then((r) => (r.ok ? (r.json() as Promise<{ stargazers_count?: unknown }>) : null))
    .then((j) => {
      const count = typeof j?.stargazers_count === "number" ? j.stargazers_count : null;
      if (count !== null) cachedStars = count;
      return count;
    })
    .catch(() => null)
    .finally(() => {
      inflightStars = null;
    });
  return inflightStars;
}

/**
 * Live GitHub star count for BaseDatum/Theuth. Starts from the build-time snapshot (`__GITHUB_STARS__`)
 * so SSR and first paint render without layout shift, then refreshes once from the GitHub REST API.
 */
function useGitHubStars(): number | null {
  const [stars, setStars] = useState<number | null>(() => cachedStars ?? __GITHUB_STARS__);
  useEffect(() => {
    let active = true;
    void fetchStars().then((count) => {
      if (active && count !== null) setStars(count);
    });
    return () => {
      active = false;
    };
  }, []);
  return stars;
}

export function GitHubIcon({ size = 15, className = "" }: { size?: number; className?: string }) {
  return (
    <svg viewBox="0 0 16 16" width={size} height={size} fill="currentColor" aria-hidden className={className}>
      <path d="M8 0C3.58 0 0 3.58 0 8c0 3.54 2.29 6.53 5.47 7.59.4.07.55-.17.55-.38 0-.19-.01-.82-.01-1.49-2.01.37-2.53-.49-2.69-.94-.09-.23-.48-.94-.82-1.13-.28-.15-.68-.52-.01-.53.63-.01 1.08.58 1.23.82.72 1.21 1.87.87 2.33.66.07-.52.28-.87.51-1.07-1.78-.2-3.64-.89-3.64-3.95 0-.87.31-1.59.82-2.15-.08-.2-.36-1.02.08-2.12 0 0 .67-.21 2.2.82.64-.18 1.32-.27 2-.27s1.36.09 2 .27c1.53-1.04 2.2-.82 2.2-.82.44 1.1.16 1.92.08 2.12.51.56.82 1.27.82 2.15 0 3.07-1.87 3.75-3.65 3.95.29.25.54.73.54 1.48 0 1.07-.01 1.93-.01 2.2 0 .21.15.46.55.38A8.01 8.01 0 0 0 16 8c0-4.42-3.58-8-8-8" />
    </svg>
  );
}

function StarIcon({ size = 12, className = "" }: { size?: number; className?: string }) {
  return (
    <svg viewBox="0 0 16 16" width={size} height={size} fill="currentColor" aria-hidden className={className}>
      <path d="M8 .25a.75.75 0 0 1 .673.418l1.882 3.815 4.21.612a.75.75 0 0 1 .416 1.279l-3.046 2.97.719 4.192a.751.751 0 0 1-1.088.791L8 12.347l-3.766 1.98a.75.75 0 0 1-1.088-.79l.72-4.194L.818 6.374a.75.75 0 0 1 .416-1.28l4.21-.611L7.327.668A.75.75 0 0 1 8 .25" />
    </svg>
  );
}

/** Square-corner GitHub stars badge matching theuth's 1px basalt chrome and monospace metadata scale. */
export function GitHubStarsBadge({ className = "" }: { className?: string }) {
  const stars = useGitHubStars();
  const label =
    stars !== null
      ? `Star theuth on GitHub (${stars} ${stars === 1 ? "star" : "stars"})`
      : "Star theuth on GitHub";
  return (
    <a
      href={GITHUB_REPO_URL}
      aria-label={label}
      className={`group inline-flex h-9 shrink-0 items-stretch border border-char bg-page/80 font-mono text-[11.5px] tracking-[0.06em] text-fg-2 transition-colors duration-150 hover:border-accent hover:bg-raised hover:text-fg sm:h-[44px] ${className}`.trim()}
    >
      <span className="inline-flex items-center gap-1.5 px-2 sm:px-3">
        <GitHubIcon size={14} className="shrink-0 text-fg transition-colors duration-150 group-hover:text-accent" />
        <span className="uppercase max-sm:hidden">GitHub</span>
      </span>
      <span className="inline-flex items-center gap-1 border-l border-well bg-raised/70 px-2 tabular-nums text-fg transition-colors duration-150 group-hover:border-accent/50 sm:px-2.5">
        <StarIcon size={12} className="shrink-0 text-amber" />
        <span>{stars !== null ? formatStars(stars) : "Star"}</span>
      </span>
    </a>
  );
}

/** Plain repository link with the GitHub mark and label. */
export function GitHubRepoLink({ className = "" }: { className?: string }) {
  return (
    <a href={GITHUB_REPO_URL} className={`nav-link gap-1.5 ${className}`.trim()}>
      <GitHubIcon size={14} className="shrink-0" />
      <span>GitHub</span>
    </a>
  );
}
