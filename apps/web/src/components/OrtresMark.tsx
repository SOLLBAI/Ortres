import {
  ORTRES_BRAND_PATH,
  ORTRES_COLORS,
  ORTRES_LAYERS,
  ortresNetworkPath,
  ortresNeuron,
  ortresSignalPath,
} from "@t3tools/shared/ortresBrand";
import { useId, type SVGProps } from "react";

const NETWORK_PATH = ortresNetworkPath();
const SIGNAL_PATH = ortresSignalPath();
const LIT_NEURONS = ORTRES_BRAND_PATH.map((index, layer) => ortresNeuron(layer, index));

/** Ortres mark: four layers of grey neurons with one glowing purple signal path. */
export function OrtresMark(props: SVGProps<SVGSVGElement>) {
  const id = `ortres-mark-${useId().replace(/:/g, "")}`;
  return (
    <svg {...props} viewBox="0 0 100 100" xmlns="http://www.w3.org/2000/svg">
      <defs>
        <linearGradient id={`${id}-tile`} x1="0" y1="0" x2="0" y2="1">
          <stop offset="0" stopColor={ORTRES_COLORS.tileTop} />
          <stop offset="1" stopColor={ORTRES_COLORS.tileBottom} />
        </linearGradient>
        <linearGradient id={`${id}-signal`} x1="0" y1="0" x2="1" y2="0">
          <stop offset="0" stopColor={ORTRES_COLORS.signalStart} />
          <stop offset="1" stopColor={ORTRES_COLORS.signalEnd} />
        </linearGradient>
        <filter id={`${id}-glow`} x="-30%" y="-30%" width="160%" height="160%">
          <feGaussianBlur stdDeviation="1.6" result="b" />
          <feMerge>
            <feMergeNode in="b" />
            <feMergeNode in="b" />
            <feMergeNode in="SourceGraphic" />
          </feMerge>
        </filter>
      </defs>
      <rect width="100" height="100" rx="22" fill={`url(#${id}-tile)`} />
      <path
        d={NETWORK_PATH}
        fill="none"
        stroke={ORTRES_COLORS.edge}
        strokeOpacity="0.32"
        strokeWidth="0.32"
      />
      <g fill={ORTRES_COLORS.neuron}>
        {ORTRES_LAYERS.flatMap((layer, l) =>
          layer.ys.map((y, i) =>
            ORTRES_BRAND_PATH[l] === i ? null : (
              <circle key={`${layer.x}-${y}`} cx={layer.x} cy={y} r="2.9" />
            ),
          ),
        )}
      </g>
      <g filter={`url(#${id}-glow)`}>
        <path
          d={SIGNAL_PATH}
          fill="none"
          stroke={`url(#${id}-signal)`}
          strokeWidth="2"
          strokeLinecap="round"
        />
        <g fill={ORTRES_COLORS.litNeuron}>
          {LIT_NEURONS.map(([x, y]) => (
            <circle key={`${x}-${y}`} cx={x} cy={y} r="3.7" />
          ))}
        </g>
      </g>
    </svg>
  );
}
