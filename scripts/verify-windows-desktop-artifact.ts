#!/usr/bin/env node

// Runs the native-load probes a cross-built Windows desktop artifact skipped,
// on a host of the target's architecture.

import * as NodeRuntime from "@effect/platform-node/NodeRuntime";
import * as NodeServices from "@effect/platform-node/NodeServices";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Logger from "effect/Logger";
import { Command, Flag } from "effect/cli";

import {
  resolveDesktopProductName,
  verifyWindowsPackagedRuntime,
  verifyWindowsResourceSignatures,
} from "./build-desktop-artifact.ts";

const verifyWindowsDesktopArtifactCli = Command.make("verify-windows-desktop-artifact", {
  appDir: Flag.String("app-dir").pipe(
    Flag.withDescription("The electron-builder `win-<arch>-unpacked` directory."),
  ),
  arch: Flag.Literals("arch", ["arm64", "x64"] as const),
  buildVersion: Flag.String("build-version").pipe(
    Flag.withDescription("The artifact's build version."),
  ),
  expectSigned: Flag.Boolean("expect-signed").pipe(
    Flag.withDescription(
      "Also require a valid Authenticode signature on the app executable and the helper executables in resources/, ortresd included (Windows hosts).",
    ),
    Flag.withDefault(false),
  ),
  verbose: Flag.Boolean("verbose").pipe(Flag.withDefault(false)),
}).pipe(
  Command.withDescription("Verify a Windows desktop artifact's packaged natives load."),
  Command.withHandler(({ appDir, arch, buildVersion, expectSigned, verbose }) =>
    Effect.gen(function* () {
      const appExecutableName = `${resolveDesktopProductName(buildVersion)}.exe`;
      yield* verifyWindowsPackagedRuntime({
        packagedAppDir: appDir,
        appExecutableName,
        targetArch: arch,
        verbose,
      });
      if (expectSigned) {
        yield* verifyWindowsResourceSignatures({ packagedAppDir: appDir, appExecutableName });
      }
      yield* Effect.log(`[verify-windows-desktop-artifact] ${appDir} passed.`);
    }),
  ),
);

// No import.meta.main guard: CI bundles this file into one module together with
// build-desktop-artifact.ts, whose own guard is defined false in that bundle.
Command.run(verifyWindowsDesktopArtifactCli, { version: "0.0.0" }).pipe(
  Effect.scoped,
  Effect.provide(Layer.mergeAll(Logger.layer([Logger.consolePretty()]), NodeServices.layer)),
  NodeRuntime.runMain,
);
