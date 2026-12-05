import { Theta } from "../components/brand";
import { Ctas, Mono, type Download } from "./ui";

/** Marker positions across the 18:00 to 08:00 track, in percent; the one beside the question hides on phones. */
const STEPS = [29, 51.8, 62, 84.5];
const DAY = [
  ["#evening", "Evening", "You hand it a goal."],
  ["#overnight", "Overnight", "It works and checks itself."],
  ["#morning", "Morning", "You see what is done."],
] as const;

export function Hero({ download }: { download: Download }) {
  return (
    <section className="pt-[clamp(56px,9vw,128px)]">
      <div className="wrap relative">
        {/* The floating mark: the brand Θ in the sky above the pyramid, top right of the hero. */}
        <div aria-hidden className="absolute top-0 right-[clamp(20px,4.5vw,64px)] text-fg-2 max-md:hidden">
          <Theta size={40} />
        </div>
        {/* The intro keeps to the left so the pyramid behind the page stays clear on the right. */}
        <div className="md:w-[54%]">
          <Mono className="block">For people with more to do than hours</Mono>
          <h1 className="display h1 mt-7">It keeps working when you stop.</h1>
          <p className="lede mt-[clamp(24px,3vw,40px)]">
            Give theuth a goal in the evening and step away. It works through the night on your own computer, checks its
            own work and asks only when something needs your yes. In the morning you get a report, not a to-do list.
          </p>
          <Ctas download={download} />
          <p className="mt-5 text-[14px] text-fg-2">
            Bring the AI model you already use or run one on your own computer.
          </p>
        </div>

        <div role="img" aria-label="One night with theuth" className="mt-[clamp(64px,9vw,120px)] border-t border-well bg-page/85 pt-[18px]">
          <div className="night-track">
            <div className="night-fill" />
            <Mono className="absolute bottom-[22px] left-[4.9%] whitespace-nowrap">18:42 goal</Mono>
            <span className="mk mk-live left-[4.9%]" />
            {STEPS.map((x) => (
              <span key={x} className={`mk ${x === 62 ? "max-sm:hidden" : ""}`} style={{ left: `${x}%` }} />
            ))}
            <span className="absolute bottom-[-11px] left-[65.7%] -ml-[11px] block bg-page text-fg">
              <Theta size={22} />
            </span>
            <Mono className="absolute bottom-[22px] left-[65.7%] -translate-x-1/2 whitespace-nowrap max-sm:bottom-[46px]">
              03:12 asked
            </Mono>
            <Mono className="absolute bottom-[22px] left-[94%] -translate-x-full whitespace-nowrap">07:10 report</Mono>
            <span className="mk mk-live left-[94%]" />
          </div>
          <div className="mt-2.5 flex justify-between">
            <Mono>18:00</Mono>
            <Mono>One night</Mono>
            <Mono>08:00</Mono>
          </div>
        </div>

        <div className="mt-[clamp(36px,5vw,64px)] grid border-t border-well bg-page/85 md:grid-cols-3">
          {DAY.map(([href, label, line]) => (
            <a
              key={href}
              href={href}
              className="group block border-well py-5 max-md:border-b md:border-r md:py-6 md:pr-6 md:pb-[30px] md:not-first:pl-6 md:last:border-r-0"
            >
              <Mono>{label}</Mono>
              <span className="display mt-2.5 block text-[clamp(1.4rem,2.2vw,2.1rem)] leading-[1.02] transition-colors duration-150 group-hover:text-accent">
                {line}
              </span>
            </a>
          ))}
        </div>
      </div>
    </section>
  );
}
