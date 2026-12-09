#!/usr/bin/env node

// @effect-diagnostics nodeBuiltinImport:off globalConsole:off -- a one-shot asset script with no Effect runtime.
// Renders every Ortres icon from the shared brand geometry, so no raster is edited by hand.
// Run from the repo root: node scripts/generate-ortres-icons.ts

import * as NodeFSP from "node:fs/promises";
import * as NodePath from "node:path";

import {
  ORTRES_COLORS,
  ortresMarkSvg,
  ortresWordmarkSvg,
  type OrtresMarkSvgOptions,
} from "@t3tools/shared/ortresBrand";
import sharp from "sharp";

import { BRAND_ASSET_PATHS } from "./lib/brand-assets.ts";
import { encodePngIco, WINDOWS_ICON_SIZES } from "./lib/icon-export.ts";

const ROOT = NodePath.resolve(import.meta.dirname, "..");
const DENSITY = 600;

/** Rounded tile with the glow at large sizes, simpler marks where detail would blur. */
function markForSize(size: number, base: OrtresMarkSvgOptions = {}): string {
  if (size <= 16) return ortresMarkSvg({ ...base, tiny: true });
  if (size <= 48) return ortresMarkSvg({ ...base, flat: true });
  return ortresMarkSvg(base);
}

async function render(svg: string, size: number): Promise<Buffer> {
  return sharp(Buffer.from(svg), { density: DENSITY }).resize(size, size).png().toBuffer();
}

/** The mark inset on a transparent canvas (macOS grid, Android safe zone). */
async function inset(svg: string, canvas: number, content: number): Promise<Buffer> {
  const offset = Math.round((canvas - content) / 2);
  return sharp({
    create: {
      width: canvas,
      height: canvas,
      channels: 4,
      background: { r: 0, g: 0, b: 0, alpha: 0 },
    },
  })
    .composite([{ input: await render(svg, content), left: offset, top: offset }])
    .png()
    .toBuffer();
}

/** Themed and notification icons: the lit path in white, alpha only. */
async function whiteSilhouette(canvas: number, content: number): Promise<Buffer> {
  const alpha = await sharp(await inset(ortresMarkSvg({ bare: true, tiny: true }), canvas, content))
    .ensureAlpha()
    .extractChannel("alpha")
    .toBuffer();
  return sharp({ create: { width: canvas, height: canvas, channels: 3, background: "#ffffff" } })
    .joinChannel(alpha)
    .png()
    .toBuffer();
}

async function write(relativePath: string, data: Buffer | string): Promise<void> {
  const target = NodePath.join(ROOT, relativePath);
  await NodeFSP.mkdir(NodePath.dirname(target), { recursive: true });
  await NodeFSP.writeFile(target, data);
  console.log(`wrote ${relativePath}`);
}

async function ico(sizes: ReadonlyArray<number>): Promise<Buffer> {
  return encodePngIco(
    await Promise.all(
      sizes.map(async (size) => ({ size, contents: await render(markForSize(size), size) })),
    ),
  );
}

async function writeChannel(paths: {
  readonly ios: string;
  readonly macos: string;
  readonly universal: string;
  readonly windowsIco: string;
  readonly faviconIco: string;
  readonly favicon16: string;
  readonly favicon32: string;
  readonly appleTouch: string;
  readonly icon192: string;
  readonly icon512: string;
}): Promise<void> {
  await write(paths.ios, await render(ortresMarkSvg({ square: true }), 1024));
  await write(paths.macos, await inset(ortresMarkSvg(), 1024, 824));
  await write(paths.universal, await render(ortresMarkSvg(), 1024));
  await write(paths.windowsIco, await ico(WINDOWS_ICON_SIZES));
  await write(paths.faviconIco, await ico([16, 32, 48]));
  await write(paths.favicon16, await render(markForSize(16), 16));
  await write(paths.favicon32, await render(markForSize(32), 32));
  await write(paths.appleTouch, await render(ortresMarkSvg({ square: true }), 180));
  await write(paths.icon192, await render(ortresMarkSvg(), 192));
  await write(paths.icon512, await render(ortresMarkSvg(), 512));
}

const P = BRAND_ASSET_PATHS;

await write("assets/brand/ortres-mark.svg", ortresMarkSvg());
await write("assets/brand/ortres-mark-flat.svg", ortresMarkSvg({ flat: true }));
await write("assets/brand/ortres-wordmark.svg", ortresWordmarkSvg());
await write("assets/brand/ortres-wordmark-light.svg", ortresWordmarkSvg({ tone: "graphite" }));
await write("assets/prod/logo.svg", ortresMarkSvg());

await writeChannel({
  ios: P.productionIosIconPng,
  macos: P.productionMacIconPng,
  universal: P.productionLinuxIconPng,
  windowsIco: P.productionWindowsIconIco,
  faviconIco: P.productionWebFaviconIco,
  favicon16: P.productionWebFavicon16Png,
  favicon32: P.productionWebFavicon32Png,
  appleTouch: P.productionWebAppleTouchIconPng,
  icon192: P.productionWebIcon192Png,
  icon512: P.productionWebIcon512Png,
});
await writeChannel({
  ios: P.nightlyIosIconPng,
  macos: P.nightlyMacIconPng,
  universal: P.nightlyLinuxIconPng,
  windowsIco: P.nightlyWindowsIconIco,
  faviconIco: P.nightlyWebFaviconIco,
  favicon16: P.nightlyWebFavicon16Png,
  favicon32: P.nightlyWebFavicon32Png,
  appleTouch: P.nightlyWebAppleTouchIconPng,
  icon192: P.nightlyWebIcon192Png,
  icon512: P.nightlyWebIcon512Png,
});
await writeChannel({
  ios: P.developmentIosIconPng,
  macos: P.developmentDesktopIconPng,
  universal: P.developmentUniversalIconPng,
  windowsIco: P.developmentWindowsIconIco,
  faviconIco: P.developmentWebFaviconIco,
  favicon16: P.developmentWebFavicon16Png,
  favicon32: P.developmentWebFavicon32Png,
  appleTouch: P.developmentWebAppleTouchIconPng,
  icon192: P.developmentWebIcon192Png,
  icon512: P.developmentWebIcon512Png,
});

// The web app's checked-in public icons are the production set.
await write("apps/web/public/favicon.ico", await ico([16, 32, 48]));
await write("apps/web/public/favicon-16x16.png", await render(markForSize(16), 16));
await write("apps/web/public/favicon-32x32.png", await render(markForSize(32), 32));
await write(
  "apps/web/public/apple-touch-icon.png",
  await render(ortresMarkSvg({ square: true }), 180),
);
await write("apps/web/public/icon-192x192.png", await render(ortresMarkSvg(), 192));
await write("apps/web/public/icon-512x512.png", await render(ortresMarkSvg(), 512));

// Android: adaptive layers keep the mark inside the 72dp safe zone of the 108dp canvas.
const MOBILE = "apps/mobile/assets";
const background = await render(
  `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><defs><linearGradient id="t" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="${ORTRES_COLORS.tileTop}"/><stop offset="1" stop-color="${ORTRES_COLORS.tileBottom}"/></linearGradient></defs><rect width="100" height="100" fill="url(#t)"/></svg>`,
  432,
);
await write(`${MOBILE}/android-icon-background-dev.png`, background);
await write(`${MOBILE}/android-icon-background-nightly.png`, background);
await write(
  `${MOBILE}/android-icon-foreground.png`,
  await inset(ortresMarkSvg({ bare: true }), 432, 288),
);
await write(`${MOBILE}/android-icon-mark.png`, await whiteSilhouette(432, 288));
for (const channel of ["dev", "nightly", "prod"] as const) {
  await write(
    `${MOBILE}/android-splash-icon-${channel}.png`,
    await inset(ortresMarkSvg(), 1152, 768),
  );
}
await write(`${MOBILE}/android-notification-icon.png`, await whiteSilhouette(96, 80));
