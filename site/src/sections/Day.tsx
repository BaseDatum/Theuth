import { Act, Cta, Ctas, INSTALL_DOCS, Mini, Mono, TESTFLIGHT, Win, type Download } from "./ui";

const TRUST = [
  {
    label: "Shows its work",
    title: "Every step is on record.",
    body: ["What it tried, what it kept and what it took back. Read as much or as little as you like."],
  },
  {
    label: "Asks first",
    title: "You decide what it does alone.",
    body: [
      "It starts out asking before it changes things. Loosen that as you come to trust it. Anything you mark as risky keeps waiting for your yes, however late it is.",
    ],
  },
  {
    label: "Yours",
    title: "It runs on your computers.",
    body: [
      "Your keys and passwords sit in an encrypted vault on your own machines. theuth uses them for you, but they are never shown to the AI model.",
      "When you choose to share something publicly, the encryption ends on your machine, not on a server in between. Only you can switch it on and you are told when it is live.",
    ],
  },
];

export function Trust() {
  return (
    <Act id="trust" time="Always" label="Why you can leave it alone" title="Leave it alone. Not in the dark.">
      <div className="grid border-t border-well bg-page/85 lg:grid-cols-3">
        {TRUST.map((c) => (
          <article
            key={c.label}
            className="border-well pt-7 pb-8 max-lg:border-b lg:border-r lg:pt-8 lg:pr-8 lg:pb-10 lg:not-first:pl-8 lg:last:border-r-0"
          >
            <Mono>{c.label}</Mono>
            <h3 className="display h3 mt-3.5 mb-3.5">{c.title}</h3>
            {c.body.map((p) => (
              <p key={p} className="text-fg-2 not-first:mt-3">
                {p}
              </p>
            ))}
          </article>
        ))}
      </div>
      <p className="mt-[clamp(28px,4vw,44px)] max-w-[46em] text-[15px] leading-relaxed text-fg-2">
        It works while the computer it runs on is on and awake. A desktop at home, a machine you leave on or a small
        cloud server of your own keeps going all night. A laptop that goes to sleep picks up where it left off when it
        wakes.
      </p>
    </Act>
  );
}

export function Phone() {
  return (
    <section id="phone" className="act">
      <div className="wrap split items-center">
        <div>
          <Mono className="block">On your phone</Mono>
          <h2 className="display mt-[18px] text-[clamp(2.3rem,4.8vw,4.4rem)] leading-none">
            Your yes can wait until coffee.
          </h2>
          <p className="lede mt-7">
            The iPhone and iPad app tells you when something needs you and shows what happened overnight. Answer from
            the kitchen. The work itself runs on your computer at home.
          </p>
          <p className="mt-5 max-w-[34em] text-fg-2">
            Prefer a chat app? Answer in Slack, Signal, Telegram or WhatsApp instead.
          </p>
          <div className="mt-7 flex">
            <Cta href={TESTFLIGHT} small="TestFlight">
              iPhone and iPad beta
            </Cta>
          </div>
        </div>
        <div
          role="img"
          aria-label="A phone showing a morning summary and a question waiting for an answer"
          className="mx-auto w-full max-w-[340px] border border-char bg-raised shadow-[12px_12px_0_var(--well)]"
        >
          <div className="flex justify-between border-b border-well px-4 py-3">
            <Mono>07:10</Mono>
            <Mono className="normal-case tracking-normal">theuth</Mono>
          </div>
          <div className="space-y-3 px-4 pt-[18px] pb-[22px] text-[14px]">
            <div className="border border-well bg-page p-3.5">
              <b className="mb-[3px] block font-medium">Overnight run finished.</b>
              <span className="text-fg-2">6 things done and checked. 1 taken back.</span>
            </div>
            <div className="border border-danger bg-page p-3.5">
              <b className="mb-[3px] block font-medium">Needs you.</b>
              <span className="text-fg-2">
                Change the price of the first trade? I held off because it changes the economy.
              </span>
              <div className="mt-2.5 flex gap-2">
                <Mini yes className="flex-1 text-center">
                  Yes
                </Mini>
                <Mini className="flex-1 text-center">Not yet</Mini>
              </div>
            </div>
            <div className="border border-well bg-page p-3.5">
              <b className="mb-[3px] block font-medium">Crane sketches ready.</b>
              <span className="text-fg-2">Two versions to look at before breakfast.</span>
            </div>
          </div>
        </div>
      </div>
    </section>
  );
}

const FILES = [
  ["Licences and renewals", "Sorted"],
  ["Course and training records", "Sorted"],
  ["Insurance and contracts", "Sorted"],
  ["Two files I could not place", "Asked"],
] as const;

export function Proof() {
  const cell = "py-8 md:py-[clamp(28px,4vw,56px)]";
  return (
    <Act id="proof" time="Other lives" label="Same habit" title="The same night. A different job.">
      <div className="grid border-t border-well bg-page/85 md:grid-cols-2">
        <div className={`${cell} md:pr-[clamp(0px,3vw,48px)]`}>
          <Mono>A finance engineer</Mono>
          <p className="quote mt-[18px]">“It helps me do the work of ten people.”</p>
          <Mono className="mt-5 block">By role. Name kept private.</Mono>
          <p className="mt-7 max-w-[34em] text-fg-2">
            The analysis that used to eat the weekend is done by the first coffee. It arrives with the few figures it
            was not sure about, marked for a second look.
          </p>
        </div>
        <div className={`${cell} border-well max-md:border-t md:border-l md:pl-[clamp(0px,3vw,48px)]`}>
          <Mono>A solo game founder</Mono>
          <p className="story mt-[18px]">One person, a whole game.</p>
          <p className="mt-6 max-w-[34em] text-fg-2">
            Every 3D model and every piece of art in the game is made in theuth. When the day's work stops, theuth plays
            the game, fixes what it finds and keeps only the changes that make it better. Mornings start with a better
            game and a short list of decisions.
          </p>
        </div>
        <div className={`${cell} grid items-start gap-x-[clamp(32px,5vw,88px)] gap-y-8 border-t border-well md:col-span-2 lg:grid-cols-2`}>
          <div>
            <Mono>A woman in medicine</Mono>
            <p className="story mt-[18px]">Her paperwork has a place now.</p>
            <p className="mt-6 max-w-[34em] text-fg-2">
              She handed it the admin side of her working life. It reads each of her files, puts it where it belongs and
              remembers how she likes things kept, so there is less to explain every week. It more or less set itself
              up.
            </p>
          </div>
          <Win flat title="Overnight · My documents" label="A list of her own admin documents sorted overnight">
            {FILES.map(([name, status]) => (
              <div
                key={name}
                className="grid grid-cols-[minmax(0,1fr)_auto] gap-3 border-b border-well py-2.5 text-[14.5px] first:border-t"
              >
                <span>{name}</span>
                <span className={`font-mono text-[12px] ${status === "Asked" ? "text-danger" : "text-fg-2"}`}>
                  {status}
                </span>
              </div>
            ))}
          </Win>
        </div>
      </div>
    </Act>
  );
}

export function Close({ download }: { download: Download }) {
  return (
    <section id="download" className="border-t border-well pt-[clamp(80px,13vw,200px)] pb-[clamp(64px,8vw,110px)]">
      <div className="wrap">
        <Mono className="block">Tonight</Mono>
        <h2 className="display mt-6 text-[clamp(2.8rem,8vw,7.5rem)] leading-none">Go and have your evening.</h2>
        <p className="lede mt-7">Hand theuth the thing you keep putting off. Look at the result in the morning.</p>
        <Ctas download={download} />
        <p className="mt-6 max-w-[40em] text-[14px] leading-relaxed text-fg-2">
          Mac with Apple silicon and macOS 15 or later. Windows 10 or 11. Linux on recent Ubuntu, Debian and Fedora.{" "}
          <a href={INSTALL_DOCS} className="text-fg underline decoration-char underline-offset-4 hover:text-accent">
            Other downloads and install notes
          </a>
        </p>
      </div>
    </section>
  );
}
