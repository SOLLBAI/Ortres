// @effect-diagnostics nodeBuiltinImport:off - Tests use Node's glob matcher to verify electron-builder exclusions.
import * as NodePath from "node:path";

import * as NodeServices from "@effect/platform-node/NodeServices";

import { assert, it } from "@effect/vitest";
import * as ConfigProvider from "effect/ConfigProvider";
import * as Deferred from "effect/Deferred";
import * as Fiber from "effect/Fiber";
import * as Exit from "effect/Exit";
import * as FileSystem from "effect/FileSystem";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as PlatformError from "effect/PlatformError";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Sink from "effect/Sink";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import { ChildProcess, ChildProcessSpawner } from "effect/process";
import { fromYaml } from "@ortres/shared/schemaYaml";

import {
  buildDesktopBundles,
  copyDesktopBuildArtifacts,
  DesktopBuildManifestRestoreError,
  BuildCommandFailedError,
  readWorkspaceConfig,
  createBuildConfig,
  DESKTOP_FILE_EXCLUSIONS,
  MAC_SIGNED_RESOURCE_BINARIES,
  PackagedOrtresdInvalidError,
  verifyWindowsResourceSignatures,
  WINDOWS_SIGNED_RESOURCE_EXECUTABLES,
  windowsConfigSignsExtraResource,
  WindowsSignatureVerificationError,
  ortresdAttachVersion,
  ortresdExecutableName,
  parseCargoPackageVersion,
  stageOrtresd,
  InvalidMacPasskeyRpDomainError,
  InvalidMacPasskeyPublishableKeyError,
  UnsupportedDesktopBuildArchitectureError,
  MacPasskeySigningConfigurationResolutionError,
  MissingMacPasskeyProvisioningProfileError,
  preflightWindowsDesktopBuild,
  renderMacPasskeyEntitlements,
  resolveMacFileExclusions,
  resolveMacWebAuthnEntitlements,
  resolveMacPasskeySigningConfiguration,
  resolveBuildOptions,
  LinuxBrowserSecretHostError,
  LinuxPackagedAppMissingError,
  MacPackagedAppMissingError,
  stageBrowserSecret,
  validateLinuxPackagedPayload,
  validateMacPackagedPayload,
  validateWindowsPackagedPayload,
  WindowsDesktopBuildPrerequisitesMissingError,
  WindowsPackagedPayloadValidationError,
} from "./build-desktop-artifact.ts";
import {
  ReleasePackageManifestError,
  releasePackageFiles,
} from "./update-release-package-versions.ts";
import * as HostProcess from "@ortres/shared/HostProcess";
import { symlinksSupported } from "@ortres/shared/testing/symlinks";

const encodeModuleUrl = Schema.encodeEffect(Schema.fromJsonString(Schema.String));
const decodePackageVersion = Schema.decodeUnknownEffect(
  Schema.fromJsonString(Schema.Struct({ version: Schema.String })),
);

function mockProcess(exitCode: number, stdout = "") {
  const encodedStdout = new TextEncoder().encode(stdout);
  return ChildProcessSpawner.makeHandle({
    pid: ChildProcessSpawner.ProcessId(1),
    exitCode: Effect.succeed(ChildProcessSpawner.ExitCode(exitCode)),
    isRunning: Effect.succeed(false),
    kill: () => Effect.void,
    unref: Effect.succeed(Effect.void),
    stdin: Sink.drain,
    stdout: stdout ? Stream.make(encodedStdout) : Stream.empty,
    stderr: Stream.empty,
    all: Stream.empty,
    getInputFd: () => Sink.drain,
    getOutputFd: () => Stream.empty,
  });
}

const writePackagedOrtresd = Effect.fn("test.writePackagedOrtresd")(function* (
  resourcesDir: string,
  executableName: string,
) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const directory = path.join(resourcesDir, "ortresd");
  yield* fs.makeDirectory(path.join(directory, "web/assets"), { recursive: true });
  yield* fs.writeFileString(path.join(directory, executableName), "ortresd");
  yield* fs.chmod(path.join(directory, executableName), 0o755);
  yield* fs.writeFileString(path.join(directory, "web/index.html"), "<html></html>");
  yield* fs.writeFileString(path.join(directory, "web/assets/index.js"), "");
  yield* fs.writeFileString(path.join(directory, "ortres-js-helper.mjs"), "");
  yield* fs.makeDirectory(path.join(directory, "node_modules/@cursor/sdk"), { recursive: true });
  yield* fs.writeFileString(path.join(directory, "node_modules/@cursor/sdk/package.json"), "{}");
});

const makeWindowsPayloadFixture = Effect.fn("test.makeWindowsPayloadFixture")(function* () {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const stageDistDir = yield* fs.makeTempDirectoryScoped({ prefix: "t3-windows-payload-test-" });
  const packagedAppDir = path.join(stageDistDir, "win-unpacked");
  const resourcesDir = path.join(packagedAppDir, "resources");
  yield* fs.makeDirectory(path.join(resourcesDir, "resource-monitor"), { recursive: true });
  yield* fs.writeFileString(
    path.join(resourcesDir, "resource-monitor/t3-resource-monitor.exe"),
    "monitor",
  );
  yield* writePackagedOrtresd(resourcesDir, "ortresd.exe");
  yield* fs.writeFileString(path.join(packagedAppDir, "t3code.exe"), "electron");
  return { stageDistDir, resourcesDir } as const;
});

const makePackagedAppFixture = Effect.fn("test.makePackagedAppFixture")(function* (input: {
  readonly resourcesPath?: string;
  readonly ortresd?: false;
}) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const stageDistDir = yield* fs.makeTempDirectoryScoped({ prefix: "t3-packaged-app-test-" });
  const resourcesDir = path.join(
    stageDistDir,
    input.resourcesPath ?? "mac-arm64/Ortres.app/Contents/Resources",
  );
  yield* fs.makeDirectory(resourcesDir, { recursive: true });
  if (input.ortresd !== false) yield* writePackagedOrtresd(resourcesDir, "ortresd");
  return { stageDistDir, resourcesDir } as const;
});

it.layer(NodeServices.layer)("build-desktop-artifact", (it) => {
  it.effect("rejects overlapping builds from another process until restoration finishes", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const root = yield* fs.makeTempDirectoryScoped({ prefix: "t3-concurrent-build-" });
      yield* fs.writeFileString(
        path.join(root, "package.json"),
        '{ "scripts": { "build:desktop": "node build.cjs" } }',
      );
      const original = '{ "version": "0.0.42", "private": true }\n';
      for (const relativePath of releasePackageFiles) {
        const filePath = path.join(root, relativePath);
        yield* fs.makeDirectory(path.dirname(filePath), { recursive: true });
        yield* fs.writeFileString(filePath, original);
      }
      yield* fs.writeFileString(
        path.join(root, "build.cjs"),
        `require("node:fs").writeFileSync("version.txt", require("./apps/server/package.json").version);`,
      );
      const restoring = yield* Deferred.make<void>();
      const resume = yield* Deferred.make<void>();
      const contenderPath = path.join(root, "contender.mjs");
      yield* fs.writeFileString(
        contenderPath,
        `import * as Effect from ${yield* encodeModuleUrl(import.meta.resolve("effect/Effect"))};
           import * as NodeServices from ${yield* encodeModuleUrl(import.meta.resolve("@effect/platform-node/NodeServices"))};
           import { buildDesktopBundles } from ${yield* encodeModuleUrl(import.meta.resolve("./build-desktop-artifact.ts"))};
           const result = await Effect.runPromise(buildDesktopBundles(process.argv[2], "0.0.44", false).pipe(
             Effect.as("success"), Effect.catch(error => Effect.succeed(error._tag)),
             Effect.scoped, Effect.provide(NodeServices.layer)));
           process.stdout.write(result);`,
      );
      const first = yield* Effect.forkChild(
        Effect.exit(buildDesktopBundles(root, "0.0.43", false)).pipe(
          Effect.provideService(FileSystem.FileSystem, {
            ...fs,
            writeFileString: (filePath, contents, options) =>
              filePath === path.join(root, releasePackageFiles[0]) && contents === original
                ? Deferred.succeed(restoring, undefined).pipe(
                    Effect.andThen(Deferred.await(resume)),
                    Effect.andThen(fs.writeFileString(filePath, contents, options)),
                  )
                : fs.writeFileString(filePath, contents, options),
          }),
        ),
      );
      yield* Deferred.await(restoring);
      yield* Effect.gen(function* () {
        const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
        const child = yield* spawner.spawn(
          ChildProcess.make(process.execPath, [contenderPath, root]),
        );
        const [stdout, stderr, exitCode] = yield* Effect.all(
          [
            child.stdout.pipe(Stream.decodeText, Stream.mkString),
            child.stderr.pipe(Stream.decodeText, Stream.mkString),
            child.exitCode,
          ],
          { concurrency: "unbounded" },
        );
        assert.equal(Number(exitCode), 0, stderr);
        assert.equal(stdout, "DesktopBuildAlreadyRunningError");
      }).pipe(Effect.ensuring(Deferred.succeed(resume, undefined)));
      const firstExit = yield* Fiber.join(first);
      assert.isTrue(Exit.isSuccess(firstExit));
      assert.equal(yield* fs.readFileString(path.join(root, "version.txt")), "0.0.43");
      for (const relativePath of releasePackageFiles) {
        assert.equal(yield* fs.readFileString(path.join(root, relativePath)), original);
      }
      yield* buildDesktopBundles(root, "0.0.44", false);
      assert.equal(yield* fs.readFileString(path.join(root, "version.txt")), "0.0.44");
      for (const relativePath of releasePackageFiles) {
        assert.equal(yield* fs.readFileString(path.join(root, relativePath)), original);
      }
    }),
  );

  it.effect("restores manifests and releases the checkout lock after interruption", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const root = yield* fs.makeTempDirectoryScoped({ prefix: "t3-interrupted-build-" });
      const original = '{ "version": "0.0.42", "private": true }\n';
      for (const relativePath of releasePackageFiles) {
        const filePath = path.join(root, relativePath);
        yield* fs.makeDirectory(path.dirname(filePath), { recursive: true });
        yield* fs.writeFileString(filePath, original);
      }
      const started = yield* Deferred.make<void>();
      const childStopped = yield* Deferred.make<{ lockExists: boolean; version: string }>();
      const build = yield* Effect.forkChild(
        buildDesktopBundles(root, "0.0.43", false).pipe(
          Effect.provideService(
            ChildProcessSpawner.ChildProcessSpawner,
            ChildProcessSpawner.make(() =>
              Effect.acquireRelease(
                Effect.succeed({ ...mockProcess(0), exitCode: Effect.never }).pipe(
                  Effect.tap(() => Deferred.succeed(started, undefined)),
                ),
                () =>
                  Effect.gen(function* () {
                    const lockExists = yield* fs.exists(path.join(root, ".desktop-build.lock"));
                    const manifest = yield* decodePackageVersion(
                      yield* fs.readFileString(path.join(root, releasePackageFiles[0])),
                    );
                    yield* Deferred.succeed(childStopped, {
                      lockExists,
                      version: manifest.version,
                    });
                  }).pipe(Effect.orDie),
              ),
            ),
          ),
          Effect.scoped,
        ),
      );
      yield* Deferred.await(started);
      const aligned = yield* decodePackageVersion(
        yield* fs.readFileString(path.join(root, releasePackageFiles[0])),
      );
      assert.equal(aligned.version, "0.0.43");
      yield* Fiber.interrupt(build);
      assert.deepEqual(yield* Deferred.await(childStopped), {
        lockExists: true,
        version: "0.0.43",
      });
      assert.isFalse(yield* fs.exists(path.join(root, ".desktop-build.lock")));
      for (const relativePath of releasePackageFiles) {
        assert.equal(yield* fs.readFileString(path.join(root, relativePath)), original);
      }
      yield* buildDesktopBundles(root, "0.0.44", false).pipe(
        Effect.provideService(
          ChildProcessSpawner.ChildProcessSpawner,
          ChildProcessSpawner.make(() => Effect.succeed(mockProcess(0))),
        ),
      );
      assert.isFalse(yield* fs.exists(path.join(root, ".desktop-build.lock")));
    }),
  );

  it.effect(
    "builds web, server and desktop with the resolved version, restores changed manifests and preserves edits to matching ones",
    () =>
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const root = yield* fs.makeTempDirectoryScoped({ prefix: "t3-desktop-build-version-" });
        const packageJson = `{
          "name": "desktop-version-fixture",
          "version": "0.0.42",
          "scripts": { "build:desktop": "node build.cjs" }
        }`;
        yield* fs.writeFileString(path.join(root, "package.json"), packageJson);
        const version = "0.0.43-nightly.20260920.2018";
        const matchingPath = "packages/contracts/package.json";
        const originals = releasePackageFiles.map((relativePath, index) => ({
          relativePath,
          contents: `{ "version": "${relativePath === matchingPath ? version : `0.0.${index + 1}`}", "name": "${relativePath}" }\r\n`,
        }));
        const afterBuild = originals.map(({ relativePath, contents }) => ({
          relativePath,
          contents:
            relativePath === matchingPath
              ? `${JSON.stringify({ version, name: matchingPath, description: "edited during compilation" })}\n`
              : contents,
        }));
        for (const { relativePath, contents } of originals) {
          const filePath = path.join(root, relativePath);
          yield* fs.makeDirectory(path.dirname(filePath), { recursive: true });
          yield* fs.writeFileString(filePath, contents);
        }
        yield* fs.writeFileString(
          path.join(root, "build.cjs"),
          `require("node:fs").writeFileSync("version.txt", [
            process.env.APP_VERSION,
            require("./apps/web/package.json").version,
            require("./apps/server/package.json").version,
            require("./apps/desktop/package.json").version
          ].join("\\n"));
          const manifest = require("./${matchingPath}");
          manifest.description = "edited during compilation";
          require("node:fs").writeFileSync("${matchingPath}", JSON.stringify(manifest) + "\\n");`,
        );
        yield* buildDesktopBundles(root, version, false);
        assert.equal(
          yield* fs.readFileString(path.join(root, "version.txt")),
          [version, version, version, version].join("\n"),
        );
        for (const { relativePath, contents } of afterBuild) {
          assert.equal(yield* fs.readFileString(path.join(root, relativePath)), contents);
        }
        assert.equal(yield* fs.readFileString(path.join(root, "package.json")), packageJson);
        yield* fs.writeFileString(path.join(root, "build.cjs"), "process.exit(1);");
        const failure = yield* Effect.flip(buildDesktopBundles(root, "0.0.44", false));
        assert.instanceOf(failure, BuildCommandFailedError);
        for (const { relativePath, contents } of afterBuild) {
          assert.equal(yield* fs.readFileString(path.join(root, relativePath)), contents);
        }
        const invalidPath = releasePackageFiles[releasePackageFiles.length - 1]!;
        yield* fs.writeFileString(path.join(root, invalidPath), "invalid manifest");
        // A successful child would leave a marker if partial alignment accidentally starts it.
        yield* fs.writeFileString(
          path.join(root, "build.cjs"),
          'require("node:fs").writeFileSync("unexpected-build.txt", "started");',
        );
        const alignmentFailure = yield* Effect.flip(buildDesktopBundles(root, "0.0.44", false));
        assert.instanceOf(alignmentFailure, ReleasePackageManifestError);
        for (const { relativePath, contents } of afterBuild) {
          assert.equal(
            yield* fs.readFileString(path.join(root, relativePath)),
            relativePath === invalidPath ? "invalid manifest" : contents,
          );
        }
        assert.isFalse(yield* fs.exists(path.join(root, "unexpected-build.txt")));
        assert.isFalse(yield* fs.exists(path.join(root, ".desktop-build.lock")));
        assert.equal(yield* fs.readFileString(path.join(root, "package.json")), packageJson);
      }),
  );

  it.effect("reports a restore failure while still restoring the remaining manifests", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const root = yield* fs.makeTempDirectoryScoped({ prefix: "t3-manifest-restore-failure-" });
      yield* fs.writeFileString(
        path.join(root, "package.json"),
        `{
          "name": "restore-fixture", "scripts": { "build:desktop": "node build.cjs" }
        }`,
      );
      yield* fs.writeFileString(path.join(root, "build.cjs"), "process.exit(0);");
      const original = '{ "version": "0.0.42" }\n';
      for (const relativePath of releasePackageFiles) {
        const filePath = path.join(root, relativePath);
        yield* fs.makeDirectory(path.dirname(filePath), { recursive: true });
        yield* fs.writeFileString(filePath, original);
      }
      const failedPath = path.join(root, releasePackageFiles[0]);
      const writeFailure = PlatformError.systemError({
        _tag: "PermissionDenied",
        module: "FileSystem",
        method: "writeFileString",
        pathOrDescriptor: failedPath,
      });
      const failure = yield* Effect.flip(buildDesktopBundles(root, "0.0.43", false)).pipe(
        Effect.provideService(FileSystem.FileSystem, {
          ...fs,
          writeFileString: (filePath, contents, options) =>
            filePath === failedPath && contents === original
              ? Effect.fail(writeFailure)
              : fs.writeFileString(filePath, contents, options),
        }),
      );
      assert.instanceOf(failure, DesktopBuildManifestRestoreError);
      assert.notEqual(yield* fs.readFileString(failedPath), original);
      for (const relativePath of releasePackageFiles.slice(1)) {
        assert.equal(yield* fs.readFileString(path.join(root, relativePath)), original);
      }
    }),
  );

  it.effect("builds no update feed from CI's repository alone", () =>
    Effect.gen(function* () {
      const preview = yield* createBuildConfig(
        "mac",
        "dmg",
        "0.0.33-pr.8182.1",
        false,
        false,
        undefined,
        undefined,
      );
      const release = yield* createBuildConfig(
        "mac",
        "dmg",
        "0.0.33",
        false,
        false,
        undefined,
        undefined,
      );

      assert.isNull(preview.publish);
      // A release that uploads only its installer must not bake a feed it never publishes.
      assert.isNull(release.publish);
    }).pipe(
      Effect.provide(
        ConfigProvider.layer(
          ConfigProvider.fromEnv({ env: { GITHUB_REPOSITORY: "SOLLBAI/Ortres" } }),
        ),
      ),
    ),
  );

  it.effect("bakes the update feed when its repository is set explicitly", () =>
    Effect.gen(function* () {
      const release = yield* createBuildConfig(
        "mac",
        "dmg",
        "0.0.33",
        false,
        false,
        undefined,
        undefined,
      );

      const previewChannel = yield* createBuildConfig(
        "mac",
        "dmg",
        "0.0.41-preview.20260912.1589",
        false,
        false,
        undefined,
        undefined,
      );

      assert.isNull(previewChannel.publish);
      assert.deepStrictEqual(release.publish, [
        {
          provider: "github",
          owner: "pingdotgg",
          repo: "t3code",
          releaseType: "release",
        },
      ]);
    }).pipe(
      Effect.provide(
        ConfigProvider.layer(
          ConfigProvider.fromEnv({
            env: {
              ORTRES_DESKTOP_UPDATE_REPOSITORY: "pingdotgg/t3code",
              GITHUB_REPOSITORY: "SOLLBAI/Ortres",
            },
          }),
        ),
      ),
    ),
  );

  it.effect("names the installer after the product and release version", () =>
    Effect.gen(function* () {
      const config = yield* createBuildConfig(
        "win",
        "nsis",
        "0.1.3-beta.1",
        false,
        false,
        undefined,
        undefined,
      );

      assert.equal(config.productName, "Ortres");
      assert.equal(config.artifactName, "Ortres-${version}-${arch}.${ext}");
    }),
  );

  it.effect("names the Electron window class in the Linux desktop entry", () =>
    Effect.gen(function* () {
      const linux = yield* createBuildConfig(
        "linux",
        "AppImage",
        "0.0.33",
        false,
        false,
        undefined,
        undefined,
      );

      assert.nestedPropertyVal(linux, "linux.desktop.entry.StartupWMClass", "com.sollbai.ortres");
    }),
  );

  it.effect("names updatable AppImages without a version and apart per channel", () =>
    Effect.gen(function* () {
      const appImageName = (version: string) =>
        createBuildConfig("linux", "AppImage", version, false, false, undefined, undefined).pipe(
          Effect.map((config) => (config.appImage as { artifactName: string }).artifactName),
        );

      const stable = yield* appImageName("0.0.37");
      const nightly = yield* appImageName("0.0.38-nightly.20261026.3740");

      assert.notInclude(stable, "${version}");
      assert.notInclude(nightly, "${version}");
      assert.notEqual(stable, nightly);
    }).pipe(
      Effect.provide(
        ConfigProvider.layer(
          ConfigProvider.fromEnv({
            env: { ORTRES_DESKTOP_UPDATE_REPOSITORY: "pingdotgg/t3code" },
          }),
        ),
      ),
    ),
  );

  it.effect("declares Calendar and Apple Events access for hosted commands in macOS builds", () =>
    Effect.gen(function* () {
      for (const version of ["0.1.0", "0.1.1-nightly.20261019.1"]) {
        for (const signed of [false, true]) {
          const config = yield* createBuildConfig(
            "mac",
            "dmg",
            version,
            signed,
            false,
            undefined,
            undefined,
          );
          const mac = config.mac as { extendInfo: Record<string, unknown> };
          for (const key of [
            "NSCalendarsUsageDescription",
            "NSCalendarsFullAccessUsageDescription",
            "NSCalendarsWriteOnlyAccessUsageDescription",
            "NSAppleEventsUsageDescription",
          ]) {
            assert.isString(mac.extendInfo[key], `${version}, signed=${signed}: ${key}`);
            assert.isNotEmpty(mac.extendInfo[key]);
          }
        }
      }
    }),
  );

  // pnpm writes "set this to true or false" placeholders into allowBuilds when a
  // tarball changes. pnpm ignores them, but the release build decode rejects them.
  it.effect("decodes the repo allowBuilds and every file: tarball it names exists", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const { allowBuilds = {} } = yield* readWorkspaceConfig();
      const repoRoot = path.join(import.meta.dirname, "..");
      for (const key of Object.keys(allowBuilds)) {
        const tarball = key.split("@file:")[1]?.replace(/\(patch_hash=[a-f0-9]+\)$/, "");
        if (tarball === undefined) continue;
        assert.isTrue(
          yield* fs.exists(path.join(repoRoot, tarball)),
          `allowBuilds names a missing tarball: ${key}`,
        );
      }
    }),
  );

  it("drops the other architecture's Darwin prebuilds from single-architecture Mac builds", () => {
    const excludes = (arch: "arm64" | "x64" | "universal", file: string) =>
      resolveMacFileExclusions(arch).some((glob) => NodePath.matchesGlob(file, glob.slice(1)));
    const x64 = [
      "node_modules/node-pty/prebuilds/darwin-x64/pty.node",
      "node_modules/objc-js/prebuilds/darwin-x64/node.napi.node",
    ];
    const arm64 = [
      "node_modules/node-pty/prebuilds/darwin-arm64/pty.node",
      "node_modules/objc-js/prebuilds/darwin-arm64/node.napi.armv8.node",
    ];

    for (const file of x64) {
      assert.isTrue(excludes("arm64", file), file);
      assert.isFalse(excludes("x64", file), file);
      assert.isFalse(excludes("universal", file), file);
    }
    for (const file of arm64) {
      assert.isTrue(excludes("x64", file), file);
      assert.isFalse(excludes("arm64", file), file);
      assert.isFalse(excludes("universal", file), file);
    }
  });

  it.effect("reports missing Windows toolchain capabilities before building", () =>
    Effect.scoped(
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const tempDir = yield* fs.makeTempDirectoryScoped({ prefix: "t3-windows-preflight-" });
        const pythonPath = path.join(tempDir, "python.exe");
        yield* fs.writeFileString(pythonPath, "python");
        const spawner = Layer.succeed(
          ChildProcessSpawner.ChildProcessSpawner,
          ChildProcessSpawner.make((command) => {
            const childProcess = command as unknown as { readonly command: string };
            const fails =
              childProcess.command === "rustc" ||
              childProcess.command === "powershell.exe" ||
              childProcess.command === pythonPath;
            return Effect.succeed(mockProcess(fails ? 1 : 0));
          }),
        );
        const error = yield* preflightWindowsDesktopBuild("x64").pipe(
          Effect.provide(
            Layer.merge(
              spawner,
              ConfigProvider.layer(
                ConfigProvider.fromEnv({ env: { npm_config_python: pythonPath } }),
              ),
            ),
          ),
          Effect.flip,
        );

        assert.instanceOf(error, WindowsDesktopBuildPrerequisitesMissingError);
        assert.deepStrictEqual(error.missing, ["rust", "python", "msvc"]);
        assert.equal(error.rustTarget, "x86_64-pc-windows-msvc");
        assert.include(error.message, "Visual Studio Build Tools components");
      }),
    ),
  );

  it.effect("does not require MSVC when reusing a prebuilt Windows resource monitor", () =>
    Effect.scoped(
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const tempDir = yield* fs.makeTempDirectoryScoped({ prefix: "t3-windows-preflight-" });
        const pythonPath = path.join(tempDir, "python.exe");
        yield* fs.writeFileString(pythonPath, "python");
        const commands: string[] = [];
        const spawner = Layer.succeed(
          ChildProcessSpawner.ChildProcessSpawner,
          ChildProcessSpawner.make((command) => {
            const childProcess = command as unknown as { readonly command: string };
            commands.push(childProcess.command);
            return Effect.succeed(mockProcess(childProcess.command === "powershell.exe" ? 1 : 0));
          }),
        );

        yield* preflightWindowsDesktopBuild("x64").pipe(
          Effect.provide(
            Layer.merge(
              spawner,
              ConfigProvider.layer(
                ConfigProvider.fromEnv({
                  env: {
                    npm_config_python: pythonPath,
                    ORTRES_DESKTOP_REUSE_RESOURCE_MONITOR: "true",
                  },
                }),
              ),
            ),
          ),
        );

        assert.notInclude(commands, "powershell.exe");
      }),
    ),
  );

  it.effect("rejects a PATH-discovered Python executable that is not Python 3", () =>
    Effect.scoped(
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const tempDir = yield* fs.makeTempDirectoryScoped({ prefix: "t3-python2-preflight-" });
        const pythonPath = path.join(tempDir, "python");
        yield* fs.writeFileString(pythonPath, "python2");
        const spawner = Layer.succeed(
          ChildProcessSpawner.ChildProcessSpawner,
          ChildProcessSpawner.make((command) => {
            const childProcess = command as unknown as {
              readonly command: string;
              readonly args: ReadonlyArray<string>;
            };
            if (childProcess.command === "python") {
              return Effect.succeed(mockProcess(0, `${pythonPath}\n`));
            }
            if (childProcess.command === pythonPath) {
              return Effect.succeed(mockProcess(1));
            }
            return Effect.succeed(mockProcess(0));
          }),
        );
        const error = yield* preflightWindowsDesktopBuild("x64").pipe(
          Effect.provide(
            Layer.merge(
              spawner,
              ConfigProvider.layer(
                ConfigProvider.fromEnv({
                  env: { ORTRES_DESKTOP_REUSE_RESOURCE_MONITOR: "true" },
                }),
              ),
            ),
          ),
          Effect.flip,
        );

        assert.instanceOf(error, WindowsDesktopBuildPrerequisitesMissingError);
        assert.deepStrictEqual(error.missing, ["python"]);
      }),
    ),
  );

  it.effect("ships ortresd and the web app as an extra resource outside app.asar", () =>
    Effect.gen(function* () {
      for (const [platform, target] of [
        ["win", "nsis"],
        ["mac", "dmg"],
        ["linux", "AppImage"],
      ] as const) {
        const config = yield* createBuildConfig(
          platform,
          target,
          "1.2.3",
          false,
          false,
          undefined,
          undefined,
        );
        const extraResources = config.extraResources as ReadonlyArray<{
          readonly from: string;
          readonly to: string;
        }>;
        assert.deepInclude(
          extraResources,
          { from: "apps/desktop/prod-resources/ortresd", to: "ortresd" },
          platform,
        );
        assert.deepInclude(
          extraResources,
          {
            from: "apps/desktop/prod-resources/ortresd/node_modules",
            to: "ortresd/node_modules",
          },
          platform,
        );
      }

      // extraResources never enter app.asar; the exclusions keep the copy that
      // prod-resources leaves in the app tree out of it too (Windows would
      // otherwise unpack the .exe a second time).
      const appFiles = [
        "apps/desktop/prod-resources/ortresd",
        "apps/desktop/prod-resources/ortresd/ortresd.exe",
        "apps/desktop/prod-resources/ortresd/web/index.html",
      ];
      for (const file of appFiles) {
        const excluded = DESKTOP_FILE_EXCLUSIONS.some(
          (pattern) => pattern.startsWith("!") && NodePath.matchesGlob(file, pattern.slice(1)),
        );
        assert.isTrue(excluded, file);
      }
    }),
  );

  it("names the ortresd binary per platform", () => {
    assert.equal(ortresdExecutableName("win"), "ortresd.exe");
    assert.isTrue(ortresdExecutableName("win").endsWith(".exe"));
    assert.equal(ortresdExecutableName("mac"), "ortresd");
    assert.equal(ortresdExecutableName("linux"), "ortresd");
  });

  it("reads only the literal [package] version of a Cargo manifest", () => {
    assert.equal(
      parseCargoPackageVersion(
        '[package]\r\nname = "ortresd"\r\nversion = "0.4.2" # bump with releases\r\n\r\n[dependencies]\r\nversion = "9"\r\n',
      ),
      "0.4.2",
    );
    assert.isUndefined(
      parseCargoPackageVersion('[dependencies]\nversion = "1"\n[package]\nname = "x"\n'),
    );
    assert.isUndefined(parseCargoPackageVersion("[package]\nversion.workspace = true\n"));
  });

  it("writes the attach line's version, with +sha only when ORTRESD_GIT_SHA is set", () => {
    assert.equal(ortresdAttachVersion("0.1.0", undefined), "0.1.0");
    assert.equal(ortresdAttachVersion("0.1.0", "  "), "0.1.0");
    assert.equal(ortresdAttachVersion("0.1.0", " abc1234 "), "0.1.0+abc1234");
  });

  it.effect("reads the real ortresd crate version", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const manifest = yield* fs.readFileString(
        NodePath.join(import.meta.dirname, "../rust/crates/ortresd/Cargo.toml"),
      );
      assert.match(parseCargoPackageVersion(manifest) ?? "", /^\d+\.\d+\.\d+/);
    }),
  );

  const makeOrtresdRepo = Effect.fn("test.makeOrtresdRepo")(function* (input: {
    readonly rustTarget: string;
    readonly executableName: string;
  }) {
    const fs = yield* FileSystem.FileSystem;
    const path = yield* Path.Path;
    const repoRoot = yield* fs.makeTempDirectoryScoped({ prefix: "t3-ortresd-stage-" });
    yield* fs.makeDirectory(path.join(repoRoot, "rust/crates/ortresd"), { recursive: true });
    yield* fs.writeFileString(
      path.join(repoRoot, "rust/crates/ortresd/Cargo.toml"),
      '[package]\nname = "ortresd"\nversion = "7.8.9"\n',
    );
    const releaseDir = path.join(repoRoot, "rust/target", input.rustTarget, "release");
    yield* fs.makeDirectory(releaseDir, { recursive: true });
    yield* fs.writeFileString(path.join(releaseDir, input.executableName), "ortresd-binary");
    const webAppDir = path.join(repoRoot, "web");
    yield* fs.makeDirectory(webAppDir);
    yield* fs.writeFileString(path.join(webAppDir, "index.html"), "web app");
    yield* fs.writeFileString(path.join(webAppDir, "index.js.map"), "{}");
    return { repoRoot, webAppDir, stageResourcesDir: path.join(repoRoot, "stage/resources") };
  });

  it.effect("stages a reused ortresd with the web app and the Linux one, and runs no cargo", () => {
    const commands: string[] = [];
    const spawnerLayer = Layer.succeed(
      ChildProcessSpawner.ChildProcessSpawner,
      ChildProcessSpawner.make((command) => {
        commands.push((command as unknown as { readonly command: string }).command);
        return Effect.succeed(mockProcess(1));
      }),
    );
    return Effect.scoped(
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const { repoRoot, webAppDir, stageResourcesDir } = yield* makeOrtresdRepo({
          rustTarget: "x86_64-pc-windows-msvc",
          executableName: "ortresd.exe",
        });

        const linuxOrtresd = path.join(repoRoot, "linux-ortresd");
        yield* fs.writeFileString(linuxOrtresd, "linux-binary");

        yield* stageOrtresd({
          repoRoot,
          stageResourcesDir,
          linuxOrtresd,
          platform: "win",
          arch: "x64",
          verbose: false,
          webAppDir,
        });

        assert.lengthOf(commands, 0);
        assert.equal(
          yield* fs.readFileString(path.join(stageResourcesDir, "ortresd/ortresd.exe")),
          "ortresd-binary",
        );
        const ortresdDir = path.join(stageResourcesDir, "ortresd");
        assert.deepStrictEqual(yield* fs.readDirectory(path.join(ortresdDir, "web")), [
          "index.html",
        ]);
        assert.equal(
          yield* fs.readFileString(path.join(ortresdDir, "linux-x64/ortresd")),
          "linux-binary",
        );
      }),
    ).pipe(
      Effect.provide(
        Layer.mergeAll(
          spawnerLayer,
          ConfigProvider.layer(
            ConfigProvider.fromEnv({ env: { ORTRES_DESKTOP_REUSE_ORTRESD: "true" } }),
          ),
        ),
      ),
    );
  });

  it.effect("builds ortresd in the rust/ workspace and stages it executable", () => {
    const commands: Array<{
      readonly command: string;
      readonly args: ReadonlyArray<string>;
      readonly options: { readonly cwd?: string };
    }> = [];
    const spawnerLayer = Layer.succeed(
      ChildProcessSpawner.ChildProcessSpawner,
      ChildProcessSpawner.make((command) => {
        commands.push(command as unknown as (typeof commands)[number]);
        return Effect.succeed(mockProcess(0));
      }),
    );
    return Effect.scoped(
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const { repoRoot, webAppDir, stageResourcesDir } = yield* makeOrtresdRepo({
          rustTarget: "aarch64-unknown-linux-gnu",
          executableName: "ortresd",
        });

        yield* stageOrtresd({
          repoRoot,
          stageResourcesDir,
          platform: "linux",
          arch: "arm64",
          verbose: false,
          webAppDir,
        });

        assert.lengthOf(commands, 1);
        assert.equal(commands[0]!.command, "cargo");
        assert.deepStrictEqual(commands[0]!.args, [
          "build",
          "--locked",
          "--release",
          "--manifest-path",
          path.join(repoRoot, "rust/crates/ortresd/Cargo.toml"),
          "--target",
          "aarch64-unknown-linux-gnu",
        ]);
        assert.equal(commands[0]!.options.cwd, path.join(repoRoot, "rust"));
        const staged = path.join(stageResourcesDir, "ortresd/ortresd");
        assert.equal(yield* fs.readFileString(staged), "ortresd-binary");
        if (NodePath.sep === "/") {
          assert.equal((yield* fs.stat(staged)).mode & 0o777, 0o755);
        }
      }),
    ).pipe(
      Effect.provide(
        Layer.mergeAll(
          spawnerLayer,
          Layer.succeed(HostProcess.Platform, "linux"),
          ConfigProvider.layer(ConfigProvider.fromEnv({ env: {} })),
        ),
      ),
    );
  });

  it.effect("refuses a Linux build on a host that cannot build the browser secret helper", () => {
    const commands: Array<{ readonly command: string }> = [];
    const spawnerLayer = Layer.succeed(
      ChildProcessSpawner.ChildProcessSpawner,
      ChildProcessSpawner.make((command) => {
        commands.push(command as unknown as (typeof commands)[number]);
        return Effect.succeed(mockProcess(0));
      }),
    );

    return Effect.gen(function* () {
      const error = yield* stageBrowserSecret({
        repoRoot: "/repo",
        stageResourcesDir: "/stage/resources",
        platform: "linux",
        arch: "x64",
        verbose: false,
      }).pipe(Effect.flip);
      assert.instanceOf(error, LinuxBrowserSecretHostError);
      assert.equal(error.hostPlatform, "darwin");
      assert.include(error.message, "Linux host");
      assert.lengthOf(commands, 0);
    }).pipe(
      Effect.provide(
        Layer.mergeAll(
          spawnerLayer,
          Layer.succeed(HostProcess.Platform, "darwin"),
          Layer.succeed(HostProcess.Architecture, "arm64"),
        ),
      ),
    );
  });

  it.effect("rejects a Windows payload without its helper executables or web app", () =>
    Effect.scoped(
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const { stageDistDir, resourcesDir } = yield* makeWindowsPayloadFixture();
        const input = { stageDistDir, targetArch: "x64" } as const;
        yield* validateWindowsPackagedPayload(input);

        const linuxError = yield* validateWindowsPackagedPayload({
          ...input,
          expectLinuxOrtresd: true,
        }).pipe(Effect.flip);
        assert.instanceOf(linuxError, WindowsPackagedPayloadValidationError);
        assert.deepStrictEqual(linuxError.missingFiles, ["ortresd/linux-x64/ortresd"]);

        yield* fs.remove(path.join(resourcesDir, "ortresd/web/index.html"));
        const webError = yield* validateWindowsPackagedPayload(input).pipe(Effect.flip);
        assert.instanceOf(webError, WindowsPackagedPayloadValidationError);
        assert.equal(webError.reason, "ortresd-missing");
        assert.deepStrictEqual(webError.missingFiles, ["ortresd/web/index.html"]);

        const resourceMonitorPath = path.join(
          resourcesDir,
          "resource-monitor/t3-resource-monitor.exe",
        );
        yield* fs.remove(resourceMonitorPath);
        yield* fs.makeDirectory(resourceMonitorPath);
        const monitorError = yield* validateWindowsPackagedPayload(input).pipe(Effect.flip);
        assert.instanceOf(monitorError, WindowsPackagedPayloadValidationError);
        assert.equal(monitorError.reason, "resource-monitor-missing");
      }),
    ),
  );

  it.effect("limits the files of a Windows payload besides the web app", () =>
    Effect.scoped(
      Effect.gen(function* () {
        const { stageDistDir } = yield* makeWindowsPayloadFixture();
        const input = { stageDistDir, targetArch: "x64" } as const;
        assert.equal(
          (yield* validateWindowsPackagedPayload({ ...input, fileLimit: 5 })).fileCount,
          5,
        );
        const error = yield* validateWindowsPackagedPayload({ ...input, fileLimit: 4 }).pipe(
          Effect.flip,
        );
        assert.instanceOf(error, WindowsPackagedPayloadValidationError);
        assert.equal(error.reason, "file-limit-exceeded");
      }),
    ),
  );

  it.effect("packages the macOS preview's PR bundle as untrusted", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const workflow = yield* fs.readFileString(
        yield* path.fromFileUrl(
          new URL("../.github/workflows/desktop-macos-preview-publish.yml", import.meta.url),
        ),
      );
      const { jobs } = yield* Schema.decodeEffect(
        fromYaml(
          Schema.Struct({
            jobs: Schema.Record(
              Schema.String,
              Schema.Struct({
                uses: Schema.optional(Schema.String),
                with: Schema.optional(Schema.Record(Schema.String, Schema.Unknown)),
              }),
            ),
          }),
        ),
      )(workflow);
      const packaging = Object.values(jobs).filter(
        (job) => job.uses === "./.github/workflows/release-desktop.yml",
      );
      assert.isNotEmpty(packaging);
      for (const job of packaging) assert.strictEqual(job.with?.untrusted_bundle, true);
    }),
  );

  it.effect("signs ortresd.exe with the other Windows helper executables", () =>
    Effect.gen(function* () {
      assert.include(WINDOWS_SIGNED_RESOURCE_EXECUTABLES, "ortresd/ortresd.exe");
      for (const hostPlatform of ["win32", "linux"]) {
        const config = yield* createBuildConfig(
          "win",
          "nsis",
          "1.2.3",
          true,
          false,
          undefined,
          undefined,
        ).pipe(Effect.provideService(HostProcess.Platform, hostPlatform));
        const winConfig = config.win as Record<string, unknown>;
        const extraResourceDirs = (config.extraResources as ReadonlyArray<{ to: string }>).map(
          (resource) => resource.to,
        );
        for (const file of WINDOWS_SIGNED_RESOURCE_EXECUTABLES) {
          assert.include(extraResourceDirs, file.split("/")[0], file);
          assert.isTrue(
            windowsConfigSignsExtraResource(winConfig, `C:/app/resources/${file}`),
            `${hostPlatform}: ${file}`,
          );
        }
        assert.isFalse(windowsConfigSignsExtraResource(winConfig, "C:/app/resources/x.json"));
      }
      assert.isFalse(windowsConfigSignsExtraResource({ signExts: ["!.exe"] }, "ortresd.exe"));
      assert.isFalse(windowsConfigSignsExtraResource({ signExecutable: false }, "ortresd.exe"));
    }).pipe(
      Effect.provide(
        ConfigProvider.layer(
          ConfigProvider.fromEnv({
            env: {
              AZURE_TRUSTED_SIGNING_PUBLISHER_NAME: "T3",
              AZURE_TRUSTED_SIGNING_ENDPOINT: "https://eus.codesigning.azure.net/",
              AZURE_TRUSTED_SIGNING_CERTIFICATE_PROFILE_NAME: "profile",
              AZURE_TRUSTED_SIGNING_ACCOUNT_NAME: "account",
            },
          }),
        ),
      ),
    ),
  );

  it.effect("leaves ortresd to the macOS signer's bundle walk with hardened runtime", () =>
    Effect.gen(function* () {
      assert.include(MAC_SIGNED_RESOURCE_BINARIES, "ortresd/ortresd");
      const config = yield* createBuildConfig(
        "mac",
        "dmg",
        "1.2.3",
        true,
        false,
        undefined,
        undefined,
      );
      const mac = config.mac as Record<string, unknown>;
      assert.match(mac.sign as string, /scripts[\\/]sign-macos\.ts$/);
      // osx-sign signs every binary under Contents/ with hardened runtime unless told otherwise.
      assert.notStrictEqual(mac.hardenedRuntime, false);
      assert.notProperty(mac, "signIgnore");
      const extraResourceDirs = (config.extraResources as ReadonlyArray<{ to: string }>).map(
        (resource) => resource.to,
      );
      for (const file of MAC_SIGNED_RESOURCE_BINARIES) {
        assert.include(extraResourceDirs, file.split("/")[0], file);
      }
    }),
  );

  it.effect("requires a valid Authenticode signature on ortresd.exe when asked", () => {
    const commands: Array<{
      readonly command: string;
      readonly options: { readonly env?: Record<string, string | undefined> };
    }> = [];
    const spawnerLayer = Layer.succeed(
      ChildProcessSpawner.ChildProcessSpawner,
      ChildProcessSpawner.make((command) => {
        commands.push(command as unknown as (typeof commands)[number]);
        const files = (commands.at(-1)!.options.env?.ORTRES_SIGNED_FILES ?? "").split("\n");
        const statuses = files.map((file) =>
          file.endsWith("ortresd.exe") && commands.length === 1 ? "NotSigned" : "Valid",
        );
        return Effect.succeed(mockProcess(0, `${statuses.join("\r\n")}\r\n`));
      }),
    );
    return Effect.gen(function* () {
      const path = yield* Path.Path;
      const packagedAppDir = path.join("C:", "dist", "win-unpacked");
      const error = yield* verifyWindowsResourceSignatures({
        packagedAppDir,
        appExecutableName: "Ortres.exe",
      }).pipe(Effect.flip);
      assert.instanceOf(error, WindowsSignatureVerificationError);
      assert.deepStrictEqual(error.invalid, [
        { file: "resources/ortresd/ortresd.exe", status: "NotSigned" },
      ]);
      assert.equal(commands[0]!.command, "powershell.exe");
      const files = commands[0]!.options.env?.ORTRES_SIGNED_FILES?.split("\n") ?? [];
      assert.lengthOf(files, 1 + WINDOWS_SIGNED_RESOURCE_EXECUTABLES.length);
      assert.equal(files[0], path.join(packagedAppDir, "Ortres.exe"));
      assert.include(files, path.join(packagedAppDir, "resources", "ortresd", "ortresd.exe"));

      yield* verifyWindowsResourceSignatures({ packagedAppDir, appExecutableName: "Ortres.exe" });
    }).pipe(Effect.provide(spawnerLayer));
  });

  it.effect("rejects packaged macOS and Linux apps without ortresd or the web app", () =>
    Effect.scoped(
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const mac = yield* makePackagedAppFixture({ ortresd: false });
        const macError = yield* validateMacPackagedPayload({
          stageDistDir: mac.stageDistDir,
        }).pipe(Effect.flip);
        assert.instanceOf(macError, PackagedOrtresdInvalidError);
        assert.deepStrictEqual(macError.problems, [
          "ortresd/ortresd is missing",
          "ortresd/web/index.html is missing",
          "ortresd/ortres-js-helper.mjs is missing",
          "ortresd/node_modules/@cursor/sdk/package.json is missing",
        ]);

        const linux = yield* makePackagedAppFixture({
          resourcesPath: "linux-x64-unpacked/resources",
        });
        yield* validateLinuxPackagedPayload({ stageDistDir: linux.stageDistDir });
        yield* fs.remove(path.join(linux.resourcesDir, "ortresd/web/index.html"));
        const linuxError = yield* validateLinuxPackagedPayload({
          stageDistDir: linux.stageDistDir,
        }).pipe(Effect.flip);
        assert.instanceOf(linuxError, PackagedOrtresdInvalidError);
        assert.deepStrictEqual(linuxError.problems, ["ortresd/web/index.html is missing"]);
      }),
    ),
  );

  it.effect("rejects a packaged Linux ortresd that is not mode 0755", () =>
    Effect.scoped(
      Effect.gen(function* () {
        if (NodePath.sep !== "/") return;
        const fs = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const linux = yield* makePackagedAppFixture({
          resourcesPath: "linux-arm64-unpacked/resources",
        });
        yield* fs.chmod(path.join(linux.resourcesDir, "ortresd/ortresd"), 0o644);
        const error = yield* validateLinuxPackagedPayload({
          stageDistDir: linux.stageDistDir,
        }).pipe(Effect.flip);
        assert.instanceOf(error, PackagedOrtresdInvalidError);
        assert.deepStrictEqual(error.problems, ["ortresd/ortresd has mode 0644, expected 0755"]);
      }),
    ),
  );

  it.effect("rejects a macOS or Linux stage without a packaged app", () =>
    Effect.scoped(
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const stageDistDir = yield* fs.makeTempDirectoryScoped({ prefix: "t3-mac-payload-test-" });
        const error = yield* validateMacPackagedPayload({ stageDistDir }).pipe(Effect.flip);
        assert.instanceOf(error, MacPackagedAppMissingError);
        const linuxError = yield* validateLinuxPackagedPayload({ stageDistDir }).pipe(Effect.flip);
        assert.instanceOf(linuxError, LinuxPackagedAppMissingError);
      }),
    ),
  );

  it("derives macOS passkey signing configuration from the Clerk publishable key", () => {
    const configuration = resolveMacPasskeySigningConfiguration({
      ORTRES_APPLE_TEAM_ID: "abc1234567",
      ORTRES_MACOS_PROVISIONING_PROFILE: "/tmp/t3code.provisionprofile",
      ORTRES_CLERK_PUBLISHABLE_KEY: `pk_test_${btoa("example.clerk.accounts.dev$")}`,
    });

    assert.deepStrictEqual(configuration, {
      appId: "com.sollbai.ortres",
      teamId: "ABC1234567",
      rpDomains: ["example.clerk.accounts.dev"],
      provisioningProfilePath: "/tmp/t3code.provisionprofile",
    });
  });

  it("normalizes explicit macOS passkey RP domains and renders required entitlements", () => {
    const configuration = resolveMacPasskeySigningConfiguration({
      ORTRES_APPLE_TEAM_ID: "ABC1234567",
      ORTRES_MACOS_PROVISIONING_PROFILE: "/tmp/t3code.provisionprofile",
      ORTRES_CLERK_PASSKEY_RP_DOMAINS:
        " Clerk.Example.com,example.clerk.accounts.dev,clerk.example.com ",
    });
    const entitlements = renderMacPasskeyEntitlements(configuration, {
      touchIdKeychainAccessGroup: undefined,
      browserPasskeys: false,
    });

    assert.deepStrictEqual(configuration.rpDomains, [
      "clerk.example.com",
      "example.clerk.accounts.dev",
    ]);
    assert.include(entitlements, "<string>ABC1234567.com.sollbai.ortres</string>");
    assert.include(entitlements, "<string>webcredentials:clerk.example.com</string>");
    assert.include(entitlements, "<string>webcredentials:example.clerk.accounts.dev</string>");
    assert.include(entitlements, "<key>com.apple.security.cs.allow-jit</key>");
    assert.match(
      entitlements,
      /<key>com\.apple\.security\.automation\.apple-events<\/key>\s*<true\/>/u,
    );
    assert.match(entitlements, /<key>com\.apple\.security\.device\.camera<\/key>\s*<true\/>/u);
    assert.match(entitlements, /<key>com\.apple\.security\.device\.audio-input<\/key>\s*<true\/>/u);
    assert.notInclude(entitlements, "keychain-access-groups");
    assert.notInclude(entitlements, "com.apple.developer.web-browser.public-key-credential");
  });

  it("grants in-app browser passkey entitlements only when the provisioning profile does", () => {
    const configuration = { appId: "com.sollbai.ortres", teamId: "ABC1234567" };
    const profile = (entitlements: string, outside = "") =>
      `0\x82\x1f\x9a\x06\t*\x86H<?xml version="1.0"?><plist version="1.0"><dict>${outside}<key>Entitlements</key><dict>${entitlements}</dict></dict></plist>\x00\x01`;
    const teamWildcardGroups = `<key>keychain-access-groups</key>
      <array>
        <string>ABC1234567.*</string>
        <string>com.apple.token</string>
      </array>`;

    assert.deepStrictEqual(resolveMacWebAuthnEntitlements(profile(""), configuration), {
      touchIdKeychainAccessGroup: undefined,
      browserPasskeys: false,
    });
    assert.deepStrictEqual(
      resolveMacWebAuthnEntitlements(
        profile("<key>keychain-access-groups</key><array><string>OTHERTEAM1.*</string></array>"),
        configuration,
      ),
      { touchIdKeychainAccessGroup: undefined, browserPasskeys: false },
    );
    assert.deepStrictEqual(
      resolveMacWebAuthnEntitlements(
        profile(
          `<!-- ${teamWildcardGroups}
          <key>com.apple.developer.web-browser.public-key-credential</key><true/> -->
          <key>com.apple.developer.web-browser.public-key-credential</key><false/>`,
          teamWildcardGroups,
        ),
        configuration,
      ),
      { touchIdKeychainAccessGroup: undefined, browserPasskeys: false },
    );
    assert.deepStrictEqual(
      resolveMacWebAuthnEntitlements(
        profile(
          `${teamWildcardGroups}
          <key>com.apple.developer.web-browser.public-key-credential</key>
          <true/>`,
        ),
        configuration,
      ),
      {
        touchIdKeychainAccessGroup: "ABC1234567.com.sollbai.ortres.webauthn",
        browserPasskeys: true,
      },
    );

    const entitlements = renderMacPasskeyEntitlements(
      { ...configuration, rpDomains: ["clerk.example.com"], provisioningProfilePath: "" },
      resolveMacWebAuthnEntitlements(
        profile(
          `${teamWildcardGroups}<key>com.apple.developer.web-browser.public-key-credential</key><true/>`,
        ),
        configuration,
      ),
    );
    assert.match(
      entitlements,
      /<key>keychain-access-groups<\/key>\s*<array>\s*<string>ABC1234567\.com\.sollbai\.ortres\.webauthn<\/string>\s*<\/array>/u,
    );
    assert.match(
      entitlements,
      /<key>com\.apple\.developer\.web-browser\.public-key-credential<\/key>\s*<true\/>/u,
    );
  });

  it("rejects incomplete macOS passkey signing configuration", () => {
    const captureError = (env: Readonly<Record<string, string | undefined>>) => {
      try {
        resolveMacPasskeySigningConfiguration(env);
      } catch (error) {
        return error;
      }
      return assert.fail("Expected passkey signing configuration to fail.");
    };

    const missingProfileError = captureError({
      ORTRES_APPLE_TEAM_ID: "ABC1234567",
      ORTRES_CLERK_PASSKEY_RP_DOMAINS: "example.clerk.accounts.dev",
    });
    assert.instanceOf(missingProfileError, MissingMacPasskeyProvisioningProfileError);
    assert.equal(
      missingProfileError.message,
      "ORTRES_MACOS_PROVISIONING_PROFILE must point to an Associated Domains provisioning profile.",
    );

    const unsafeDomain =
      "https://domain-user:domain-secret@example.clerk.accounts.dev/path?token=query-secret";
    const invalidDomainError = captureError({
      ORTRES_APPLE_TEAM_ID: "ABC1234567",
      ORTRES_MACOS_PROVISIONING_PROFILE: "/tmp/t3code.provisionprofile",
      ORTRES_CLERK_PASSKEY_RP_DOMAINS: unsafeDomain,
    });
    assert.instanceOf(invalidDomainError, InvalidMacPasskeyRpDomainError);
    assert.equal(invalidDomainError.reason, "scheme-not-allowed");
    assert.equal(invalidDomainError.inputLength, unsafeDomain.length);
    assert.equal(invalidDomainError.message, "Invalid passkey RP domain (scheme-not-allowed).");
    assert.notProperty(invalidDomainError, "domain");
    assert.notProperty(invalidDomainError, "cause");
    const serializedInvalidDomainError = JSON.stringify(invalidDomainError);
    assert.notInclude(serializedInvalidDomainError, unsafeDomain);
    assert.notInclude(serializedInvalidDomainError, "domain-user");
    assert.notInclude(serializedInvalidDomainError, "domain-secret");
    assert.notInclude(serializedInvalidDomainError, "query-secret");
    assert.throws(
      () =>
        resolveMacPasskeySigningConfiguration({
          ORTRES_APPLE_TEAM_ID: "ABC1234567",
          ORTRES_MACOS_PROVISIONING_PROFILE: "/tmp/t3code.provisionprofile",
          ORTRES_CLERK_PASSKEY_RP_DOMAINS: "example.clerk.accounts.dev:8443",
        }),
      /Invalid passkey RP domain/u,
    );
    const invalidPublishableKeyError = captureError({
      ORTRES_APPLE_TEAM_ID: "ABC1234567",
      ORTRES_MACOS_PROVISIONING_PROFILE: "/tmp/t3code.provisionprofile",
      ORTRES_CLERK_PUBLISHABLE_KEY: "pk_test_%",
    });
    assert.instanceOf(invalidPublishableKeyError, InvalidMacPasskeyPublishableKeyError);
    assert.ok(invalidPublishableKeyError.cause);
    assert.equal(invalidPublishableKeyError.message, "ORTRES_CLERK_PUBLISHABLE_KEY is invalid.");
    assert.notProperty(invalidPublishableKeyError, "publishableKey");
    assert.notInclude(invalidPublishableKeyError.message, "pk_test_%");
  });

  it("wraps unknown passkey signing configuration defects without copying cause text", () => {
    const secret = "pk_test_do-not-retain";
    const cause = new Error(secret);
    const error = MacPasskeySigningConfigurationResolutionError.fromCause(cause);

    assert.instanceOf(error, MacPasskeySigningConfigurationResolutionError);
    assert.strictEqual(error.cause, cause);
    assert.equal(error.message, "Failed to resolve macOS passkey signing configuration.");
    assert.notInclude(error.message, secret);
  });

  it.effect("signs Windows builds with signtool on Windows and the jsign hook elsewhere", () =>
    Effect.gen(function* () {
      const signedWinConfig = (hostPlatform: string) =>
        createBuildConfig("win", "nsis", "1.2.3", true, false, undefined, undefined).pipe(
          Effect.map((config) => config.win as Record<string, unknown>),
          Effect.provideService(HostProcess.Platform, hostPlatform),
        );

      const onWindows = yield* signedWinConfig("win32");
      assert.equal((onWindows.azureSignOptions as Record<string, unknown>).publisherName, "T3");
      assert.notProperty(onWindows, "signtoolOptions");

      const onLinux = yield* signedWinConfig("linux");
      assert.notProperty(onLinux, "azureSignOptions");
      const signtoolOptions = onLinux.signtoolOptions as Record<string, unknown>;
      assert.match(signtoolOptions.sign as string, /scripts[\\/]lib[\\/]windows-jsign\.ts$/);
      assert.deepStrictEqual(signtoolOptions.signingHashAlgorithms, ["sha256"]);
      assert.deepStrictEqual(signtoolOptions.publisherName, ["T3"]);
    }).pipe(
      Effect.provide(
        ConfigProvider.layer(
          ConfigProvider.fromEnv({
            env: {
              AZURE_TRUSTED_SIGNING_PUBLISHER_NAME: "T3",
              AZURE_TRUSTED_SIGNING_ENDPOINT: "https://eus.codesigning.azure.net/",
              AZURE_TRUSTED_SIGNING_CERTIFICATE_PROFILE_NAME: "profile",
              AZURE_TRUSTED_SIGNING_ACCOUNT_NAME: "account",
            },
          }),
        ),
      ),
    ),
  );

  it.effect("rejects universal builds on Linux and Windows before staging binaries", () =>
    Effect.gen(function* () {
      for (const platform of ["linux", "win"] as const) {
        const error = yield* Effect.flip(
          resolveBuildOptions({
            platform: Option.some(platform),
            target: Option.none(),
            arch: Option.some("universal"),
            buildVersion: Option.none(),
            outputDir: Option.none(),
            skipBuild: Option.none(),
            keepStage: Option.none(),
            signed: Option.none(),
            verbose: Option.none(),
            mockUpdates: Option.none(),
            mockUpdateServerPort: Option.none(),
            linuxOrtresd: Option.none(),
          }),
        );

        assert.instanceOf(error, UnsupportedDesktopBuildArchitectureError);
        assert.deepStrictEqual(error.supportedArchitectures, ["x64", "arm64"]);
      }
    }),
  );

  it.effect("preserves explicit false boolean flags over true env defaults", () =>
    Effect.gen(function* () {
      const resolved = yield* resolveBuildOptions({
        platform: Option.some("mac"),
        target: Option.none(),
        arch: Option.some("arm64"),
        buildVersion: Option.none(),
        outputDir: Option.some("release-test"),
        skipBuild: Option.some(false),
        keepStage: Option.some(false),
        signed: Option.some(false),
        verbose: Option.some(false),
        mockUpdates: Option.some(false),
        mockUpdateServerPort: Option.none(),
        linuxOrtresd: Option.none(),
      }).pipe(
        Effect.provide(
          ConfigProvider.layer(
            ConfigProvider.fromEnv({
              env: {
                ORTRES_DESKTOP_SKIP_BUILD: "true",
                ORTRES_DESKTOP_KEEP_STAGE: "true",
                ORTRES_DESKTOP_SIGNED: "true",
                ORTRES_DESKTOP_VERBOSE: "true",
                ORTRES_DESKTOP_MOCK_UPDATES: "true",
              },
            }),
          ),
        ),
      );

      assert.equal(resolved.skipBuild, false);
      assert.equal(resolved.keepStage, false);
      assert.equal(resolved.signed, false);
      assert.equal(resolved.verbose, false);
      assert.equal(resolved.mockUpdates, false);
    }),
  );
});

it.effect("preserves packaged app directories from the dir target", () =>
  Effect.gen(function* () {
    const fs = yield* FileSystem.FileSystem;
    const path = yield* Path.Path;
    const root = yield* fs.makeTempDirectoryScoped({ prefix: "t3-dir-artifact-" });
    const stage = path.join(root, "stage");
    const output = path.join(root, "output");
    const app = path.join("mac-arm64", "Ortres.app", "Contents");
    yield* fs.makeDirectory(path.join(stage, app), { recursive: true });
    yield* fs.writeFileString(path.join(stage, app, "Info.plist"), "built-app");
    yield* fs.writeFileString(path.join(stage, "builder-debug.yml"), "debug");
    const copied = yield* copyDesktopBuildArtifacts(stage, output, true);
    assert.include(copied, path.join(output, "mac-arm64"));
    assert.equal(yield* fs.readFileString(path.join(output, app, "Info.plist")), "built-app");
    assert.equal(yield* fs.readFileString(path.join(stage, app, "Info.plist")), "built-app");
    yield* fs.remove(path.join(stage, app, "Info.plist"));
    yield* fs.writeFileString(path.join(stage, app, "New.plist"), "rebuilt-app");
    yield* copyDesktopBuildArtifacts(stage, output, true);
    assert.isFalse(yield* fs.exists(path.join(output, app, "Info.plist")));
    assert.equal(yield* fs.readFileString(path.join(output, app, "New.plist")), "rebuilt-app");
    const filesOnly = yield* copyDesktopBuildArtifacts(stage, path.join(root, "files-only"));
    assert.deepEqual(filesOnly, [path.join(root, "files-only", "builder-debug.yml")]);
    assert.isFalse(yield* fs.exists(path.join(root, "files-only", "mac-arm64")));
    yield* fs.remove(path.join(stage, "mac-arm64"), { recursive: true });
    yield* fs.writeFileString(path.join(stage, "mac-arm64"), "flattened");
    yield* copyDesktopBuildArtifacts(stage, output, true);
    assert.equal(yield* fs.readFileString(path.join(output, "mac-arm64")), "flattened");
  }).pipe(Effect.provide(NodeServices.layer), Effect.scoped),
);

it.effect.skipIf(!symlinksSupported)("preserves relative links when replacing dir artifacts", () =>
  Effect.gen(function* () {
    const fs = yield* FileSystem.FileSystem;
    const path = yield* Path.Path;
    const root = yield* fs.makeTempDirectoryScoped({ prefix: "t3-dir-artifact-links-" });
    const stage = path.join(root, "stage");
    const output = path.join(root, "output");
    const app = path.join("mac-arm64", "Ortres.app", "Contents");
    yield* fs.makeDirectory(path.join(stage, app), { recursive: true });
    yield* fs.writeFileString(path.join(stage, app, "Info.plist"), "built-app");
    yield* fs.symlink("Info.plist", path.join(stage, app, "Current"));
    yield* copyDesktopBuildArtifacts(stage, output, true);
    assert.equal(yield* fs.readLink(path.join(output, app, "Current")), "Info.plist");
    assert.equal(yield* fs.readFileString(path.join(output, app, "Current")), "built-app");

    yield* fs.remove(path.join(stage, app, "Current"));
    yield* fs.writeFileString(path.join(stage, app, "New.plist"), "rebuilt-app");
    yield* fs.symlink("New.plist", path.join(stage, app, "Current"));
    yield* copyDesktopBuildArtifacts(stage, output, true);
    assert.equal(yield* fs.readLink(path.join(output, app, "Current")), "New.plist");
    assert.equal(yield* fs.readFileString(path.join(output, app, "Current")), "rebuilt-app");
  }).pipe(Effect.provide(NodeServices.layer), Effect.scoped),
);
