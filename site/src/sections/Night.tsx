import type { ReactNode } from "react";
import { Act, Mini, Mono, Win } from "./ui";

const GOALS = [
  ["A game founder", "Make the first ten minutes of the game easier to understand."],
  ["A finance engineer", "Get the month end analysis done and checked."],
  ["Someone in medicine with a drawer of paperwork", "Sort two years of my own admin documents."],
] as const;

const PLAN = [
  "Run the playtest bot through the opening and note every place a new player gets stuck.",
  "Fix what breaks and redraw what reads badly.",
  "Replay the opening after every change and keep it only if players get stuck less.",
  "Leave prices and the economy alone and ask you in the morning.",
];

export function Evening() {
  return (
    <Act id="evening" time="18:42" label="Evening" title="Hand it a goal.">
      <div className="split">
        <div>
          <p className="lede">
            Say what you want the way you would brief a good assistant. Say what is off limits and what it should ask
            you about. Then go and have dinner.
          </p>
          <ul className="mt-9 border-t border-well">
            {GOALS.map(([who, goal]) => (
              <li
                key={who}
                className="border-b border-well py-4 font-display text-[clamp(1.35rem,2vw,1.7rem)] leading-[1.12] tracking-[-0.01em]"
              >
                <Mono className="mb-1.5 block text-[10.5px]">{who}</Mono>
                {goal}
              </li>
            ))}
          </ul>
        </div>
        <Win title="Harbour game · tonight" label="A chat in which a game founder hands theuth a goal for the night">
          <div className="ml-auto max-w-[92%] border border-well bg-page px-4 py-3.5 text-[15px] leading-normal">
            <Mono className="mb-1.5 block">You · 18:42</Mono>
            Tonight: make the first ten minutes less confusing for new players. Fix anything that breaks. Keep the art
            style as it is. Ask me before you touch prices or the economy.
          </div>
          <div className="mt-3.5 max-w-[92%] border border-well px-4 py-3.5 text-[15px] leading-normal">
            <Mono className="mb-1.5 block normal-case tracking-normal">theuth</Mono>
            Understood. My plan for the night:
            <ul className="mt-2 ml-[18px] list-disc text-fg-2">
              {PLAN.map((p) => (
                <li key={p}>{p}</li>
              ))}
            </ul>
            <p className="mt-2.5 text-fg-2">Your report will be ready by 7.</p>
          </div>
          <div className="mt-5 flex items-center gap-3 border border-accent px-3.5 py-3 text-accent">
            <i className="blink size-2 bg-accent" />
            <Mono className="text-accent">Working. You can step away.</Mono>
          </div>
        </Win>
      </div>
    </Act>
  );
}

const VERBS = [
  [
    "One",
    "It works.",
    "It breaks the goal into pieces, does them one by one and keeps going until the goal is met or it reaches a call that is yours to make.",
  ],
  [
    "Two",
    "It checks itself.",
    "Give it a way to measure and it keeps only what measures better. Anything that makes things worse is taken back, with a note on why.",
  ],
  [
    "Three",
    "It asks when it should.",
    "Small calls it makes. Anything you marked as yours waits for your answer while it gets on with the rest of the night where it can.",
  ],
] as const;

type Tag = "plain" | "ok" | "ask";
const LOG: { t: string; tag: string; tone: Tag; text: ReactNode; note?: string }[] = [
  {
    t: "22:04",
    tag: "Started",
    tone: "plain",
    text: "Ran the playtest bot through the opening 40 times and wrote down every place it got stuck.",
    note: "Three spots: the dock tutorial, the first trade, the map screen.",
  },
  {
    t: "23:30",
    tag: "Done",
    tone: "ok",
    text: "Redrew the harbour crane so it reads clearly from far away. Kept your style and your colours.",
    note: "Two versions saved. I kept the second.",
  },
  {
    t: "01:15",
    tag: "Checked",
    tone: "ok",
    text: "Fixed a crash when the dock is full, then replayed the opening to be sure it was gone.",
    note: "It was.",
  },
  {
    t: "02:40",
    tag: "Taken back",
    tone: "plain",
    text: "Tried bigger coin rewards in the first trade. New players got through faster but the second hour got dull, so I undid it.",
    note: "It is in the report so you can decide.",
  },
  {
    t: "03:12",
    tag: "Asked",
    tone: "ask",
    text: (
      <>
        <strong className="font-medium">Waiting on you.</strong> The first trade only makes sense if one price changes.
        That is the economy, so I have left it alone.
      </>
    ),
    note: "Moved on to the map screen.",
  },
  { t: "05:50", tag: "Done", tone: "ok", text: "Wrote your morning report." },
];
const TONE: Record<Tag, string> = {
  plain: "border-char text-fg-2",
  ok: "border-accent text-accent",
  ask: "border-danger text-danger",
};

export function Overnight() {
  return (
    <Act id="overnight" time="22:04 to 06:40" label="Overnight" title="You sleep. It carries on.">
      <div className="mb-[clamp(36px,5vw,64px)] grid border-t border-well bg-page/85 md:grid-cols-3">
        {VERBS.map(([n, h, p]) => (
          <div
            key={n}
            className="border-well py-6 max-md:border-b md:border-r md:pt-[26px] md:pr-7 md:pb-[30px] md:not-first:pl-7 md:last:border-r-0"
          >
            <Mono>{n}</Mono>
            <h3 className="display h3 mt-3 mb-3.5">{h}</h3>
            <p className="text-[16px] text-fg-2">{p}</p>
          </div>
        ))}
      </div>
      <Win
        title="Overnight log · Harbour game"
        label="An overnight log showing work done, checked, taken back and one question held for the owner"
      >
        <div className="border-t border-well">
          {LOG.map((r) => (
            <div
              key={r.t}
              className="grid grid-cols-[auto_1fr] items-start gap-x-3.5 gap-y-1.5 border-b border-well py-3.5 text-[15px] last:border-b-0 sm:grid-cols-[64px_96px_minmax(0,1fr)]"
            >
              <span className="pt-0.5 font-mono text-[12px] text-fg-2">{r.t}</span>
              <span
                className={`justify-self-start border px-1.5 py-[3px] text-center font-mono text-[10px] tracking-[0.08em] whitespace-nowrap uppercase ${TONE[r.tone]}`}
              >
                {r.tag}
              </span>
              <p className="max-sm:col-span-2">
                {r.text}
                {r.note && <em className="mt-0.5 block text-[14px] text-fg-2 not-italic">{r.note}</em>}
              </p>
            </div>
          ))}
        </div>
      </Win>
    </Act>
  );
}

const DONE = [
  ["New players get stuck less", "Stuck 11 times in 40 runs before, 2 after."],
  ["Dock crash fixed", "Replayed the opening, no crash."],
  ["New harbour crane", "Two versions to look at."],
] as const;
const COUNTS = [
  ["6", "Done", "text-accent"],
  ["1", "Taken back", ""],
  ["2", "Need you", "text-danger"],
] as const;

export function Morning() {
  return (
    <Act id="morning" time="07:10" label="Morning" title="Wake up to progress.">
      <div className="split">
        <div>
          <p className="lede">
            A short report with the answer first. What is done. What it took back. The few things that need your yes,
            each with its reason.
          </p>
          <p className="mt-6 max-w-[34em] text-fg-2">
            You do not have to read a log to trust it. The full record is there when you want it. Every step says what
            was tried and what came of it.
          </p>
        </div>
        <Win
          title="Morning report · Harbour game"
          label="A morning report listing finished work and two decisions waiting for the owner"
        >
          <div className="mb-5 flex flex-wrap items-baseline justify-between gap-4 border-b border-well pb-4">
            <p className="font-display text-[clamp(1.6rem,3vw,2.4rem)] leading-none tracking-[-0.02em]">
              Good morning. The opening is clearer.
            </p>
            <Mono>07:10</Mono>
          </div>
          <div className="mb-[22px] grid grid-cols-3 border border-well">
            {COUNTS.map(([n, label, tone]) => (
              <div key={label} className="border-r border-well px-3.5 py-3 last:border-r-0">
                <b className={`block font-display text-[2.2rem] leading-none font-normal tracking-[-0.02em] ${tone}`}>
                  {n}
                </b>
                <Mono>{label}</Mono>
              </div>
            ))}
          </div>
          <div className="grid gap-[22px] md:grid-cols-2">
            <div>
              <Mono className="mb-2.5 block">Done and checked</Mono>
              <ul className="border-t border-well">
                {DONE.map(([h, s]) => (
                  <li key={h} className="border-b border-well py-2.5 text-[14.5px]">
                    {h}
                    <span className="block text-[13px] text-fg-2">{s}</span>
                  </li>
                ))}
              </ul>
            </div>
            <div>
              <Mono className="mb-2.5 block">Needs your yes</Mono>
              <div className="mb-3 border border-danger p-3.5 text-[14.5px]">
                <p>Change the price of the first trade?</p>
                <p className="mt-1 text-[13.5px] text-fg-2">It is the one thing still slowing the start.</p>
                <div className="mt-3 flex flex-wrap gap-2">
                  <Mini yes>Yes, try it</Mini>
                  <Mini>Not yet</Mini>
                </div>
              </div>
              <div className="border border-char p-3.5 text-[14.5px]">
                <p>Keep the shorter map tutorial?</p>
                <div className="mt-3 flex flex-wrap gap-2">
                  <Mini yes>Keep</Mini>
                  <Mini>Show me first</Mini>
                </div>
              </div>
            </div>
          </div>
        </Win>
      </div>
    </Act>
  );
}
