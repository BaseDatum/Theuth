import { useEffect, useState, type ReactNode } from "react";
import { GITHUB_REPO_URL } from "../components/github";

export const GITHUB = GITHUB_REPO_URL;
export const TESTFLIGHT = "https://testflight.apple.com/join/6YFRTrNH";
export const INSTALL_DOCS = "/docs/getting-started/installation";
const RELEASES_API = "https://api.github.com/repos/BaseDatum/Theuth/releases/latest";
/** Release artifacts are attached to each GitHub Release tag as v<version>/theuth_<version>_<target>. */
const artifact = (v: string, target: string) => `${GITHUB}/releases/download/v${v}/theuth_${v}_${target}`;

type Os = "macos" | "windows" | "linux" | "ios";

/** The primary desktop artifact per OS; iOS has none and falls back to the closing section. */
const DESKTOP: Record<Exclude<Os, "ios">, { label: string; target: string }> = {
  macos: { label: "macOS", target: "macos-aarch64.dmg" },
  windows: { label: "Windows", target: "windows-x86_64-setup.exe" },
  linux: { label: "Linux", target: "linux-x86_64.AppImage" },
};

/** navigator.userAgentData.platform where Chromium ships it, the UA string elsewhere; anything unrecognised is a Mac. */
function detectOs(): Os {
  const uad: unknown = Reflect.get(navigator, "userAgentData");
  const platform = uad && typeof uad === "object" && "platform" in uad && typeof uad.platform === "string" ? uad.platform : "";
  const p = (platform || navigator.userAgent).toLowerCase();
  if (p.includes("iphone") || p.includes("ipad") || p.includes("ipod")) return "ios";
  if (p.includes("windows")) return "windows";
  if (p.includes("linux") || p.includes("x11") || p.includes("android")) return "linux";
  return "macos";
}

export type Download = {
  label: string;
  href: string;
  platform: Exclude<Os, "ios"> | null;
  version: string;
};

/**
 * The OS-detected desktop download. macOS is the stable prerendered default; the real OS is detected after hydration
 * to avoid a markup mismatch. Newer GitHub Releases are followed at runtime when reachable, else __RELEASE_VERSION__.
 */
export function useDownload(): Download {
  const [version, setVersion] = useState(__RELEASE_VERSION__);
  const [os, setOs] = useState<Os>("macos");
  useEffect(() => {
    setOs(detectOs());
    fetch(RELEASES_API, { headers: { Accept: "application/vnd.github+json" } })
      .then((r) => (r.ok ? (r.json() as Promise<{ tag_name?: string }>) : null))
      .then((j) => {
        const tag = j?.tag_name?.replace(/^v/, "");
        if (tag) setVersion(tag);
      })
      .catch(() => {});
  }, []);
  if (os === "ios") return { label: "Download", href: "#download", platform: null, version };
  const d = DESKTOP[os];
  return { label: `Download for ${d.label}`, href: artifact(version, d.target), platform: os, version };
}

/** Uppercase mono label: eyebrows, captions, window titles. */
export function Mono({ className = "", children }: { className?: string; children: ReactNode }) {
  return <span className={`mono ${className}`.trim()}>{children}</span>;
}

/** Two-line call to action: the label and a small mono line under it. */
export function Cta({
  href,
  primary = false,
  small,
  dlPlatform,
  dlVersion,
  children,
}: {
  href: string;
  primary?: boolean;
  small: string;
  dlPlatform?: string | null;
  dlVersion?: string | null;
  children: ReactNode;
}) {
  return (
    <a
      href={href}
      data-dl-platform={dlPlatform ?? undefined}
      data-dl-version={dlPlatform && dlVersion ? dlVersion : undefined}
      className={`cta ${primary ? "cta-primary" : ""}`.trim()}
    >
      {children}
      <small>{small}</small>
    </a>
  );
}

export function Ctas({ download, className = "mt-9" }: { download: Download; className?: string }) {
  return (
    <div className={`flex flex-wrap gap-3 ${className}`}>
      <Cta
        href={download.href}
        primary
        small="macOS · Windows · Linux"
        dlPlatform={download.platform}
        dlVersion={download.version}
      >
        {download.label}
      </Cta>
      <Cta href={TESTFLIGHT} small="TestFlight">
        iPhone and iPad beta
      </Cta>
    </div>
  );
}

/** An app window mockup: a title bar with three square dots and a pane. Decorative, so it reads as one image. */
export function Win({ title, label, flat = false, children }: { title: string; label: string; flat?: boolean; children: ReactNode }) {
  return (
    <div role="img" aria-label={label} className={`min-w-0 border border-char bg-raised ${flat ? "" : "shadow-[12px_12px_0_var(--well)]"}`}>
      <div className="flex items-center gap-3.5 border-b border-char bg-well px-3.5 py-2.5">
        <div className="flex gap-1.5" aria-hidden>
          <i className="size-[9px] border border-fg-2 opacity-70" />
          <i className="size-[9px] border border-fg-2 opacity-70" />
          <i className="size-[9px] border border-fg-2 opacity-70" />
        </div>
        <Mono className="mr-11 min-w-0 flex-1 truncate text-center text-[10.5px]">{title}</Mono>
      </div>
      <div className="p-[clamp(14px,2.2vw,28px)]">{children}</div>
    </div>
  );
}

/** Small square button inside a mockup. Not interactive. */
export function Mini({ yes = false, className = "", children }: { yes?: boolean; className?: string; children: ReactNode }) {
  return (
    <span
      className={`border px-3 py-[7px] font-mono text-[10.5px] tracking-[0.08em] uppercase ${
        yes ? "border-accent bg-accent text-accent-fg" : "border-char text-fg"
      } ${className}`.trim()}
    >
      {children}
    </span>
  );
}

/** One act of the night: a hairline-topped section with the time, its name and the heading. */
export function Act({ id, time, label, title, children }: { id: string; time: string; label: string; title: string; children: ReactNode }) {
  return (
    <section id={id} className="act">
      <div className="wrap">
        <div className="mb-[clamp(36px,5vw,72px)]">
          <p className="flex flex-wrap items-baseline gap-x-[18px] gap-y-1.5">
            <b className="font-display text-[clamp(1.4rem,2.4vw,2rem)] font-normal tracking-[-0.02em] whitespace-nowrap text-accent">
              {time}
            </b>
            <Mono className="whitespace-nowrap">{label}</Mono>
          </p>
          <h2 className="display h2 mt-6">{title}</h2>
        </div>
        {children}
      </div>
    </section>
  );
}
