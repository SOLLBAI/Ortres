import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, it } from "@effect/vitest";
import * as HostProcess from "@ortres/shared/HostProcess";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";
import { Command } from "effect/cli";
import { TestConsole } from "effect/testing";

import packageJson from "../../package.json" with { type: "json" };
import { SERVICE_LAUNCHER_PROTOCOL } from "../cloud/serviceProtocol.ts";
import { OrtresdFolders } from "../ortresd/OrtresdProcess.ts";
import { servicePreflightCommand } from "./servicePreflight.ts";

it.layer(NodeServices.layer)("__service-preflight", (it) => {
  it.effect("blocks an update whose ortresd does not start, only with the switch on", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const root = yield* fs.makeTempDirectoryScoped({ prefix: "ortres-preflight-" });
      // Not a program, so the system refuses to start it.
      const ortresd = path.join(root, "ortresd");
      yield* fs.writeFileString(ortresd, "");
      const preflight = (environment: NodeJS.ProcessEnv) =>
        Command.runWith(servicePreflightCommand, { version: "0.0.0" })([
          "--database-path",
          path.join(root, "state.sqlite"),
          "--launcher-protocol",
          String(SERVICE_LAUNCHER_PROTOCOL),
        ]).pipe(
          Effect.provideService(HostProcess.Environment, environment),
          Effect.provideService(OrtresdFolders, {
            released: path.join(root, "released"),
            built: [],
          }),
        );
      yield* preflight({ ORTRES_ORTRESD_PATH: ortresd });
      yield* preflight({ ORTRES_ORTRESD: "1", ORTRES_ORTRESD_PATH: ortresd });
      yield* preflight({ ORTRES_ORTRESD: "1", ORTRES_ORTRESD_PATH: path.join(root, "none") });

      const answers = (yield* TestConsole.logLines).map((line) => JSON.parse(String(line)));
      const ready = {
        status: "ready",
        version: packageJson.version,
        launcherProtocol: SERVICE_LAUNCHER_PROTOCOL,
      };
      assert.deepStrictEqual(answers[0], ready);
      assert.strictEqual(answers[1].status, "blocked");
      assert.strictEqual(answers[1].version, packageJson.version);
      assert.include(answers[1].reason, "The current version keeps running.");
      assert.notInclude(answers[1].reason, root);
      assert.deepStrictEqual(answers[2], ready);
    }),
  );
});
