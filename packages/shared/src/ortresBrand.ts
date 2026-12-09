/**
 * Ortres brand geometry, shared by the in-app mark, the splash screens and the icon generator.
 * The mark is a 100x100 tile: four layers of grey neurons with one purple signal path.
 */

export interface OrtresLayer {
  readonly x: number;
  readonly ys: ReadonlyArray<number>;
}

export const ORTRES_LAYERS: ReadonlyArray<OrtresLayer> = [
  { x: 12, ys: [17.5, 30.5, 43.5, 56.5, 69.5, 82.5] },
  { x: 37, ys: [30.5, 43.5, 56.5, 69.5] },
  { x: 63, ys: [11, 24, 37, 50, 63, 76, 89] },
  { x: 88, ys: [30.5, 43.5, 56.5, 69.5] },
];

/** The neuron the purple brand path passes through in each layer. */
export const ORTRES_BRAND_PATH: ReadonlyArray<number> = [5, 2, 6, 0];

export const ORTRES_COLORS = {
  tileTop: "#14121f",
  tileBottom: "#07070d",
  edge: "#b9bac4",
  neuron: "#8e8f99",
  signalStart: "#9f7bff",
  signalEnd: "#c4adff",
  litNeuron: "#b998ff",
  glow: "#8b5cf6",
} as const;

export type OrtresPoint = readonly [number, number];

export function ortresNeuron(layer: number, index: number): OrtresPoint {
  const entry = ORTRES_LAYERS[layer];
  return [entry?.x ?? 0, entry?.ys[index] ?? 0];
}

function round(value: number): string {
  return Number(value.toFixed(2)).toString();
}

/** S-curve between two neurons, flat where it meets each one. */
export function ortresEdgePath(from: OrtresPoint, to: OrtresPoint): string {
  const mid = (from[0] + to[0]) / 2;
  return `M${round(from[0])} ${round(from[1])}C${round(mid)} ${round(from[1])} ${round(mid)} ${round(to[1])} ${round(to[0])} ${round(to[1])}`;
}

/** Every edge between neighbouring layers, as one path. */
export function ortresNetworkPath(): string {
  const edges: string[] = [];
  for (let layer = 0; layer < ORTRES_LAYERS.length - 1; layer++) {
    const from = ORTRES_LAYERS[layer];
    const to = ORTRES_LAYERS[layer + 1];
    if (!from || !to) continue;
    from.ys.forEach((_, i) => {
      to.ys.forEach((__, j) => {
        edges.push(ortresEdgePath(ortresNeuron(layer, i), ortresNeuron(layer + 1, j)));
      });
    });
  }
  return edges.join(" ");
}

/** The signal path through a chosen neuron per layer (the brand path by default). */
export function ortresSignalPath(picks: ReadonlyArray<number> = ORTRES_BRAND_PATH): string {
  const segments: string[] = [];
  for (let layer = 0; layer < picks.length - 1; layer++) {
    segments.push(
      ortresEdgePath(
        ortresNeuron(layer, picks[layer] ?? 0),
        ortresNeuron(layer + 1, picks[layer + 1] ?? 0),
      ),
    );
  }
  return segments.join(" ");
}

export interface OrtresMarkSvgOptions {
  /** Small icon sizes: no edges and heavier strokes so the path still reads. */
  readonly flat?: boolean;
  /** Tiny favicons: the tile and the lit path only. */
  readonly tiny?: boolean;
  /** Full-bleed square tile, for platforms that mask the corners themselves. */
  readonly square?: boolean;
  /** Transparent background: no tile. */
  readonly bare?: boolean;
  readonly size?: number;
}

/** The mark as a standalone SVG document, used by the icon generator and the desktop splash. */
export function ortresMarkSvg(options: OrtresMarkSvgOptions = {}): string {
  const flat = options.flat === true || options.tiny === true;
  const c = ORTRES_COLORS;
  const neurons: string[] = [];
  const lit: string[] = [];
  ORTRES_LAYERS.forEach((layer, l) => {
    layer.ys.forEach((y, i) => {
      if (ORTRES_BRAND_PATH[l] === i) {
        lit.push(`<circle cx="${round(layer.x)}" cy="${round(y)}" r="${flat ? 4.8 : 3.7}"/>`);
      } else if (options.tiny !== true) {
        neurons.push(`<circle cx="${round(layer.x)}" cy="${round(y)}" r="${flat ? 3.4 : 2.9}"/>`);
      }
    });
  });
  const dims =
    options.size === undefined ? "" : ` width="${options.size}" height="${options.size}"`;
  return [
    `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"${dims}>`,
    "<defs>",
    `<linearGradient id="ortres-tile" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="${c.tileTop}"/><stop offset="1" stop-color="${c.tileBottom}"/></linearGradient>`,
    `<linearGradient id="ortres-signal" x1="0" y1="0" x2="1" y2="0"><stop offset="0" stop-color="${c.signalStart}"/><stop offset="1" stop-color="${c.signalEnd}"/></linearGradient>`,
    `<filter id="ortres-glow" x="-30%" y="-30%" width="160%" height="160%"><feGaussianBlur stdDeviation="${flat ? 1.2 : 1.6}" result="b"/><feMerge><feMergeNode in="b"/><feMergeNode in="b"/><feMergeNode in="SourceGraphic"/></feMerge></filter>`,
    "</defs>",
    options.bare === true
      ? ""
      : `<rect width="100" height="100" rx="${options.square === true ? 0 : 22}" fill="url(#ortres-tile)"/>`,
    options.bare === true || options.square === true
      ? ""
      : `<rect x="0.5" y="0.5" width="99" height="99" rx="21.5" fill="none" stroke="#ffffff" stroke-opacity="0.06"/>`,
    flat
      ? ""
      : `<path d="${ortresNetworkPath()}" fill="none" stroke="${c.edge}" stroke-opacity="0.32" stroke-width="0.32"/>`,
    `<g fill="${c.neuron}">${neurons.join("")}</g>`,
    `<g filter="url(#ortres-glow)"><path d="${ortresSignalPath()}" fill="none" stroke="url(#ortres-signal)" stroke-width="${flat ? 4 : 2}" stroke-linecap="round"/><g fill="${c.litNeuron}">${lit.join("")}</g></g>`,
    "</svg>",
  ].join("");
}

/**
 * ORTRES wordmark: letter centerlines on a 980x100 box, stroked 20 wide and clipped to y 0..100
 * (stems run past the baseline so the clip gives them flat feet).
 */
export const ORTRES_WORDMARK = {
  width: 980,
  height: 100,
  stroke: 20,
  silver: [
    "M36 10H114A26 26 0 0 1 140 36V64A26 26 0 0 1 114 90H36A26 26 0 0 1 10 64V36A26 26 0 0 1 36 10Z",
    "M190 110V10H288A22 22 0 0 1 310 32V34A22 22 0 0 1 288 56H190M256 56L318 110",
    "M415 10V110",
    "M520 110V10H618A22 22 0 0 1 640 32V34A22 22 0 0 1 618 56H520M586 56L648 110",
    "M810 10H690V90H810",
    "M980 10H870A20 20 0 0 0 850 30A20 20 0 0 0 870 50H950A20 20 0 0 1 970 70A20 20 0 0 1 950 90H840",
  ],
  /** The T's bar and the E's middle bar, drawn in purple. */
  accent: ["M350 10H480", "M700 50H792"],
  /** Thin cut down the T's stem. */
  slit: "M415 24V100",
} as const;

export type OrtresWordmarkTone = "chrome" | "graphite";

export const ORTRES_WORDMARK_TONES: Record<
  OrtresWordmarkTone,
  {
    readonly silver: ReadonlyArray<readonly [string, string]>;
    readonly accent: ReadonlyArray<readonly [string, string]>;
    readonly bevel: string;
    readonly slit: string;
    readonly glowOpacity: number;
  }
> = {
  chrome: {
    silver: [
      ["0", "#ffffff"],
      ["0.36", "#e6e8ef"],
      ["0.5", "#9da2ae"],
      ["0.58", "#cfd2db"],
      ["1", "#f5f6f9"],
    ],
    accent: [
      ["0", "#c9b5ff"],
      ["0.45", "#8d60ff"],
      ["0.6", "#6c3cf0"],
      ["1", "#ab8dff"],
    ],
    bevel: "#555866",
    slit: "#2a2b33",
    glowOpacity: 0.55,
  },
  graphite: {
    silver: [
      ["0", "#5a5e6a"],
      ["0.4", "#3a3d47"],
      ["0.52", "#1d1f26"],
      ["0.6", "#3b3e48"],
      ["1", "#5d616d"],
    ],
    accent: [
      ["0", "#8f6bff"],
      ["0.5", "#6a3df0"],
      ["1", "#8a66ff"],
    ],
    bevel: "#9a9daa",
    slit: "#e8e9ee",
    glowOpacity: 0.25,
  },
};

/** Padding around the wordmark box, room for the glow. */
export const ORTRES_WORDMARK_PAD = 24;

/** The wordmark as a standalone SVG document. */
export function ortresWordmarkSvg(
  options: {
    readonly tone?: OrtresWordmarkTone;
    readonly glow?: boolean;
    readonly id?: string;
  } = {},
): string {
  const tone = ORTRES_WORDMARK_TONES[options.tone ?? "chrome"];
  const id = options.id ?? "ortres-wm";
  const w = ORTRES_WORDMARK;
  const pad = ORTRES_WORDMARK_PAD;
  const stops = (list: ReadonlyArray<readonly [string, string]>) =>
    list.map(([offset, color]) => `<stop offset="${offset}" stop-color="${color}"/>`).join("");
  const all = [...w.silver, ...w.accent].join(" ");
  const glow =
    options.glow === false
      ? ""
      : `<g filter="url(#${id}-g)"><path d="${all}" fill="none" stroke="${ORTRES_COLORS.glow}" stroke-opacity="${tone.glowOpacity}" stroke-width="${w.stroke + 6}" clip-path="url(#${id}-c)"/></g>`;
  return [
    `<svg xmlns="http://www.w3.org/2000/svg" viewBox="${-pad} ${-pad} ${w.width + pad * 2} ${w.height + pad * 2}" role="img" aria-label="Ortres">`,
    "<defs>",
    `<linearGradient id="${id}-s" x1="0" y1="0" x2="0" y2="100" gradientUnits="userSpaceOnUse">${stops(tone.silver)}</linearGradient>`,
    `<linearGradient id="${id}-a" x1="0" y1="0" x2="0" y2="100" gradientUnits="userSpaceOnUse">${stops(tone.accent)}</linearGradient>`,
    `<clipPath id="${id}-c"><rect x="-10" y="0" width="${w.width + 20}" height="${w.height}"/></clipPath>`,
    `<clipPath id="${id}-b"><rect x="-10" y="-1.5" width="${w.width + 20}" height="${w.height + 3}"/></clipPath>`,
    `<filter id="${id}-g" x="-10%" y="-60%" width="120%" height="220%"><feGaussianBlur stdDeviation="9"/></filter>`,
    "</defs>",
    glow,
    `<path d="${all}" fill="none" clip-path="url(#${id}-b)" stroke="${tone.bevel}" stroke-width="${w.stroke + 3}"/>`,
    `<g clip-path="url(#${id}-c)" fill="none" stroke-linejoin="miter">`,
    `<path d="${w.silver.join(" ")}" stroke="url(#${id}-s)" stroke-width="${w.stroke}"/>`,
    `<path d="${w.accent.join(" ")}" stroke="url(#${id}-a)" stroke-width="${w.stroke}"/>`,
    `<path d="${w.slit}" stroke="${tone.slit}" stroke-width="2.2"/>`,
    "</g>",
    "</svg>",
  ].join("");
}
