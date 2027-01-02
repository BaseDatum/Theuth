import { Theta, Wordmark } from "./components/brand";
import { GitHubRepoLink, GitHubStarsBadge } from "./components/github";
import { Close, Phone, Proof, Trust } from "./sections/Day";
import { Hero } from "./sections/Hero";
import { Evening, Morning, Overnight } from "./sections/Night";
import { Pyramid } from "./Pyramid";
import { useDownload } from "./sections/ui";

const navLink = "nav-link font-mono text-[11.5px] tracking-[0.08em] text-fg-2 uppercase";

function Logo() {
  return (
    <a href="/" aria-label="theuth home" className="nav-link shrink-0 gap-2 px-0! text-fg sm:gap-2.5">
      <Theta />
      <Wordmark />
    </a>
  );
}

const FOOTER: [string, string][] = [
  ["Docs", "/docs"],
  ["Quickstart", "/docs/getting-started"],
  ["Why theuth", "/docs/getting-started/why-theuth"],
  ["Statistics", "/statistics"],
];

/** Direction B: one night with theuth, from the evening goal to the morning report. */
export function App() {
  const download = useDownload();
  return (
    <div className="text-[17px] leading-[1.55]">
      <a href="#main" className="skip-link btn btn-primary">
        Skip to content
      </a>
      <Pyramid />
      <header className="border-b border-well">
        <div className="wrap flex h-16 items-center justify-between gap-2 sm:gap-4">
          <Logo />
          <nav aria-label="Primary" className="flex items-center gap-x-2 sm:gap-x-5">
            <a href="#evening" className={`${navLink} max-md:hidden`}>
              How it works
            </a>
            <a href="#trust" className={`${navLink} max-md:hidden`}>
              Trust
            </a>
            <a href="/docs" className={navLink}>
              Docs
            </a>
            <a href="/statistics" className={`${navLink} max-lg:hidden`}>
              Statistics
            </a>
            <GitHubStarsBadge />
            <a href="#download" className="btn max-sm:h-9! max-sm:px-3! max-sm:text-[12.5px]! text-[13px]">
              Download
            </a>
          </nav>
        </div>
      </header>

      <main id="main">
        <Hero download={download} />
        <Evening />
        <Overnight />
        <Morning />
        <Trust />
        <Phone />
        <Proof />
        <Close download={download} />
      </main>

      <footer className="border-t border-well pt-7 pb-11">
        <div className="wrap flex flex-wrap items-center justify-between gap-x-8 gap-y-4">
          <Logo />
          <p className="text-[14px] text-fg-2">
            Curious about the detail?{" "}
            <a href="/docs" className="underline decoration-char underline-offset-4 hover:text-accent">
              Everything it can do is in the docs.
            </a>
          </p>
          <nav aria-label="Footer" className="flex flex-wrap items-center gap-x-6">
            {FOOTER.map(([label, href]) => (
              <a key={href} href={href} className="nav-link text-[14px] text-fg-2">
                {label}
              </a>
            ))}
            <GitHubRepoLink className="text-[14px] text-fg-2" />
          </nav>
        </div>
      </footer>
    </div>
  );
}
