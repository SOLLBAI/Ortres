/**
 * The app's one status palette: every surface showing where work stands picks its color here, so
 * a color always means one state. Theme tokens only; running is the info color and always pulses,
 * so it never reads as done. PR states are not statuses and keep their own colors.
 */
export type StatusTone = "running" | "needs-you" | "failed" | "done" | "idle";

export interface StatusToneStyle {
  /** Background class for a round status dot. */
  readonly dotClass: string;
  /** Text class for a label or icon in this status. */
  readonly textClass: string;
  /** The theme color itself, for inline styles (`color-mix`, SVG fills). */
  readonly cssColor: string;
  /** Running pulses everywhere; nothing else does. */
  readonly pulse: boolean;
}

/** The pulse animation a running status adds; it stops for people who reduce motion. */
export const STATUS_PULSE_CLASS = "motion-safe:animate-status-pulse";

export const STATUS_PALETTE: Readonly<Record<StatusTone, StatusToneStyle>> = {
  running: {
    dotClass: "bg-info",
    textClass: "text-info-foreground",
    cssColor: "var(--info)",
    pulse: true,
  },
  "needs-you": {
    dotClass: "bg-warning",
    textClass: "text-warning-foreground",
    cssColor: "var(--warning)",
    pulse: false,
  },
  failed: {
    dotClass: "bg-error",
    textClass: "text-error-foreground",
    cssColor: "var(--error)",
    pulse: false,
  },
  done: {
    dotClass: "bg-success",
    textClass: "text-success-foreground",
    cssColor: "var(--success)",
    pulse: false,
  },
  idle: {
    dotClass: "bg-muted-foreground/50",
    textClass: "text-muted-foreground",
    cssColor: "var(--muted-foreground)",
    pulse: false,
  },
};

/** The dot classes for a tone, with the pulse when it is running. */
export function statusDotClass(tone: StatusTone): string {
  const style = STATUS_PALETTE[tone];
  return style.pulse ? `${style.dotClass} ${STATUS_PULSE_CLASS}` : style.dotClass;
}
