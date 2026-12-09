import { useGT } from "gt-react";
import type { ReactNode } from "react";

import { OrtresWordmark } from "../OrtresWordmark";

const PROJECT_SLOT = "";
const PRODUCT_NAME = "Ortres";

/** Draft hero: the chrome "ORTRES" wordmark with the project picker sitting in the question below it. */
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

  return (
    <div className="relative flex w-full flex-col items-center [@media(max-height:28rem)]:sr-only">
      <h1 aria-label={PRODUCT_NAME} className="w-[min(40rem,88%)] cursor-default select-none">
        <OrtresWordmark aria-hidden className="block h-auto w-full overflow-visible" />
      </h1>
      <p className="mt-2 flex w-full items-center justify-center text-sm text-foreground/70">
        {before}
        <span className="mx-1 inline-flex items-center">{children}</span>
        {after}
      </p>
    </div>
  );
}
