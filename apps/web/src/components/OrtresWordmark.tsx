import {
  ORTRES_COLORS,
  ORTRES_WORDMARK,
  ORTRES_WORDMARK_PAD,
  ORTRES_WORDMARK_TONES,
  type OrtresWordmarkTone,
} from "@t3tools/shared/ortresBrand";
import { useId, type SVGProps } from "react";

const W = ORTRES_WORDMARK;
const ALL_LETTERS = [...W.silver, ...W.accent].join(" ");
const SILVER_LETTERS = W.silver.join(" ");
const ACCENT_LETTERS = W.accent.join(" ");
export const ORTRES_WORDMARK_VIEWBOX = `${-ORTRES_WORDMARK_PAD} ${-ORTRES_WORDMARK_PAD} ${W.width + ORTRES_WORDMARK_PAD * 2} ${W.height + ORTRES_WORDMARK_PAD * 2}`;

function Letters({
  id,
  tone,
  glow,
  className,
}: {
  id: string;
  tone: OrtresWordmarkTone;
  glow: boolean;
  className?: string;
}) {
  const colors = ORTRES_WORDMARK_TONES[tone];
  const key = `${id}-${tone}`;
  return (
    <g className={className}>
      <defs>
        <linearGradient
          id={`${key}-s`}
          x1="0"
          y1="0"
          x2="0"
          y2="100"
          gradientUnits="userSpaceOnUse"
        >
          {colors.silver.map(([offset, color]) => (
            <stop key={offset} offset={offset} stopColor={color} />
          ))}
        </linearGradient>
        <linearGradient
          id={`${key}-a`}
          x1="0"
          y1="0"
          x2="0"
          y2="100"
          gradientUnits="userSpaceOnUse"
        >
          {colors.accent.map(([offset, color]) => (
            <stop key={offset} offset={offset} stopColor={color} />
          ))}
        </linearGradient>
      </defs>
      {glow ? (
        <g filter={`url(#${id}-g)`}>
          <path
            d={ALL_LETTERS}
            fill="none"
            stroke={ORTRES_COLORS.glow}
            strokeOpacity={colors.glowOpacity}
            strokeWidth={W.stroke + 6}
            clipPath={`url(#${id}-c)`}
          />
        </g>
      ) : null}
      <path
        d={ALL_LETTERS}
        fill="none"
        clipPath={`url(#${id}-b)`}
        stroke={colors.bevel}
        strokeWidth={W.stroke + 3}
      />
      <g clipPath={`url(#${id}-c)`} fill="none" strokeLinejoin="miter">
        <path d={SILVER_LETTERS} stroke={`url(#${key}-s)`} strokeWidth={W.stroke} />
        <path d={ACCENT_LETTERS} stroke={`url(#${key}-a)`} strokeWidth={W.stroke} />
        <path d={W.slit} stroke={colors.slit} strokeWidth="2.2" />
      </g>
    </g>
  );
}

/**
 * "ORTRES" wordmark: chrome letters with a purple T bar and E bar, and a soft violet glow.
 * `tone="auto"` shows chrome in the dark theme and graphite in the light one.
 */
export function OrtresWordmark({
  tone = "auto",
  glow = true,
  ...props
}: SVGProps<SVGSVGElement> & { tone?: "auto" | OrtresWordmarkTone; glow?: boolean }) {
  const id = `ortres-wm-${useId().replace(/:/g, "")}`;
  return (
    <svg viewBox={ORTRES_WORDMARK_VIEWBOX} xmlns="http://www.w3.org/2000/svg" {...props}>
      <defs>
        <clipPath id={`${id}-c`}>
          <rect x="-10" y="0" width={W.width + 20} height={W.height} />
        </clipPath>
        <clipPath id={`${id}-b`}>
          <rect x="-10" y="-1.5" width={W.width + 20} height={W.height + 3} />
        </clipPath>
        <filter id={`${id}-g`} x="-10%" y="-60%" width="120%" height="220%">
          <feGaussianBlur stdDeviation="9" />
        </filter>
      </defs>
      {tone === "auto" ? (
        <>
          <Letters id={id} tone="graphite" glow={glow} className="dark:hidden" />
          <Letters id={id} tone="chrome" glow={glow} className="hidden dark:inline" />
        </>
      ) : (
        <Letters id={id} tone={tone} glow={glow} />
      )}
    </svg>
  );
}
