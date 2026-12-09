import {
  ORTRES_BRAND_PATH,
  ORTRES_WORDMARK,
  ortresNeuron,
  ortresSignalPath,
} from "@t3tools/shared/ortresBrand";
import type { ColorValue } from "react-native";
import Svg, { Circle, ClipPath, Defs, G, Path, Rect } from "react-native-svg";
import { withUniwind } from "uniwind";

const ThemedPath = withUniwind(Path);
const ThemedCircle = withUniwind(Circle);

const LETTERS = [...ORTRES_WORDMARK.silver, ...ORTRES_WORDMARK.accent].join(" ");
const SIGNAL_PATH = ortresSignalPath();
const LIT_NEURONS = ORTRES_BRAND_PATH.map((index, layer) => ortresNeuron(layer, index));

interface MonochromeProps {
  readonly height: number;
  readonly color?: ColorValue;
  readonly colorClassName?: string;
}

/** "ORTRES" wordmark in one themed color, for headers. */
export function OrtresWordmark(props: MonochromeProps) {
  const { width, height, stroke } = ORTRES_WORDMARK;
  return (
    <Svg
      // oxlint-disable-next-line t3code/no-untranslated-copy -- product name
      accessibilityLabel="Ortres"
      height={props.height}
      width={(props.height * width) / height}
      viewBox={`0 0 ${width} ${height}`}
    >
      <Defs>
        <ClipPath id="ortres-letters">
          <Rect x={-10} y={0} width={width + 20} height={height} />
        </ClipPath>
      </Defs>
      <G clipPath="url(#ortres-letters)">
        <ThemedPath
          d={LETTERS}
          color={props.color}
          colorClassName={props.colorClassName}
          fill="none"
          stroke="currentColor"
          strokeWidth={stroke}
          strokeLinejoin="miter"
        />
      </G>
    </Svg>
  );
}

/** The mark's signal path and its four neurons in one themed color, for small icons. */
export function OrtresGlyph(props: MonochromeProps) {
  return (
    <Svg
      // oxlint-disable-next-line t3code/no-untranslated-copy -- product name
      accessibilityLabel="Ortres"
      height={props.height}
      width={props.height}
      viewBox="4 4 92 92"
    >
      <ThemedPath
        d={SIGNAL_PATH}
        color={props.color}
        colorClassName={props.colorClassName}
        fill="none"
        stroke="currentColor"
        strokeWidth={9}
        strokeLinecap="round"
      />
      {LIT_NEURONS.map(([x, y]) => (
        <ThemedCircle
          key={`${x}-${y}`}
          cx={x}
          cy={y}
          r={8}
          color={props.color}
          colorClassName={props.colorClassName}
          fill="currentColor"
        />
      ))}
    </Svg>
  );
}
