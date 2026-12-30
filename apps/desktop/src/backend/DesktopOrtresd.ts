import * as HostProcess from "@ortres/shared/HostProcess";
import * as Effect from "effect/Effect";

import * as DesktopEnvironment from "../app/DesktopEnvironment.ts";

/** Development only: an ortresd to run instead of `rust/target/debug/ortresd`. */
export const BINARY_PATH_ENV = "ORTRES_ORTRESD_PATH";
/** Development only: the Linux ortresd for the WSL backend, as a Windows path. */
export const LINUX_BINARY_PATH_ENV = "ORTRES_ORTRESD_LINUX_PATH";

export interface OrtresdBinary {
  readonly path: string;
  /** What to tell the user when nothing is at `path`. */
  readonly missingReason: string;
}

const developmentHelp = (path: string, variable: string, cargo: string) =>
  `The Ortres server (ortresd) is missing at ${path}. Build it with \`${cargo}\` in rust/, or set ${variable} to one from a release.`;

export const packagedBinaryPath = (
  environment: Pick<
    DesktopEnvironment.DesktopEnvironment["Service"],
    "path" | "platform" | "resourcesPath"
  >,
) =>
  environment.path.join(
    environment.resourcesPath,
    "ortresd",
    environment.platform === "win32" ? "ortresd.exe" : "ortresd",
  );

/** The server of this machine. */
export const resolveBinary = Effect.fn("desktop.ortresd.resolveBinary")(function* () {
  const environment = yield* DesktopEnvironment.DesktopEnvironment;
  if (environment.isPackaged) {
    const path = packagedBinaryPath(environment);
    return {
      path,
      missingReason: `The Ortres server (ortresd) is missing from this installation at ${path}. Reinstall Ortres.`,
    } satisfies OrtresdBinary;
  }
  const path =
    (yield* HostProcess.Environment)[BINARY_PATH_ENV]?.trim() ||
    environment.path.join(
      environment.rootDir,
      "rust/target/debug",
      environment.platform === "win32" ? "ortresd.exe" : "ortresd",
    );
  return {
    path,
    missingReason: developmentHelp(path, BINARY_PATH_ENV, "cargo build -p ortresd"),
  } satisfies OrtresdBinary;
});

/** The server the WSL backend copies into the distribution. */
export const resolveLinuxBinary = Effect.fn("desktop.ortresd.resolveLinuxBinary")(function* () {
  const environment = yield* DesktopEnvironment.DesktopEnvironment;
  if (environment.isPackaged) {
    const path = environment.path.join(
      environment.resourcesPath,
      "ortresd",
      `linux-${environment.processArch}`,
      "ortresd",
    );
    return {
      path,
      missingReason: `This Ortres build has no server for WSL: ${path} is missing. Install a build that includes WSL support.`,
    } satisfies OrtresdBinary;
  }
  const target = `${environment.processArch === "arm64" ? "aarch64" : "x86_64"}-unknown-linux-gnu`;
  const path =
    (yield* HostProcess.Environment)[LINUX_BINARY_PATH_ENV]?.trim() ||
    environment.path.join(environment.rootDir, "rust/target", target, "debug/ortresd");
  return {
    path,
    missingReason: developmentHelp(
      path,
      LINUX_BINARY_PATH_ENV,
      `cargo build -p ortresd --target ${target}`,
    ),
  } satisfies OrtresdBinary;
});
