import { useGT } from "gt-react";
import { useRef, type CSSProperties, type PointerEvent, type ReactNode } from "react";

import { OrtresWordmark } from "../OrtresWordmark";

const PROJECT_SLOT = "\uE000";

const LENS = "radial-gradient(circle 44px at var(--mx) var(--my), #000 55%, transparent 100%)";
/* oxlint-disable shadcn/no-arbitrary-values -- brand wordmark glow and lens blur */
const HEADING_CLASS =
  "relative aspect-[562/50] w-[min(44rem,92%)] cursor-default select-none drop-shadow-[0_0_10px_rgba(56,189,248,0.6)]";
const LENS_CLASS = "absolute inset-0 opacity-45 blur-[5px]";
/* oxlint-enable shadcn/no-arbitrary-values */
const PRODUCT_NAME = "Ortres";
const HOLE = "radial-gradient(circle 44px at var(--mx) var(--my), transparent 55%, #000 100%)";

/** Draft hero: interactive "ORTRES" wordmark with the project picker sitting in the question below it. */
export function DraftHeroProjectHeading({
  children,
  projectName: _projectName,
}: {
  children?: ReactNode;
  projectName: string;
}) {
  const gt = useGT();
  // One sentence for translators; the layout places the project picker at the placeholder.
  const [before = "", after = ""] = gt("What should we build in {project}?", {
    project: PROJECT_SLOT,
  }).split(PROJECT_SLOT);
  const ref = useRef<HTMLHeadingElement>(null);

  const move = (event: PointerEvent<HTMLHeadingElement>) => {
    const el = ref.current;
    if (!el) return;
    const box = el.getBoundingClientRect();
    el.style.setProperty("--mx", `${event.clientX - box.left}px`);
    el.style.setProperty("--my", `${event.clientY - box.top}px`);
  };
  const leave = () => {
    ref.current?.style.setProperty("--mx", "-999px");
    ref.current?.style.setProperty("--my", "-999px");
  };

  return (
    <div className="relative flex w-full flex-col items-center [@media(max-height:28rem)]:sr-only">
      <h1
        ref={ref}
        aria-label={PRODUCT_NAME}
        onPointerMove={move}
        onPointerLeave={leave}
        style={{ "--mx": "-999px", "--my": "-999px" } as CSSProperties}
        className={HEADING_CLASS}
      >
        <span className="absolute inset-0" style={{ maskImage: HOLE, WebkitMaskImage: HOLE }}>
          <OrtresWordmark
            variant="dots"
            aria-hidden
            className="block h-full w-full overflow-visible"
          />
        </span>
        <span className={LENS_CLASS} style={{ maskImage: LENS, WebkitMaskImage: LENS }}>
          <OrtresWordmark
            variant="dots"
            aria-hidden
            className="block h-full w-full overflow-visible"
          />
        </span>
      </h1>
      <p className="mt-2 flex w-full items-center justify-center text-sm text-foreground/70">
        {before}
        <span className="mx-1 inline-flex items-center">{children}</span>
        {after}
      </p>
    </div>
  );
}
