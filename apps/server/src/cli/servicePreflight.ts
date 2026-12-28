import * as Console from "effect/Console";
import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";
import { Command, Flag } from "effect/cli";

import { runServicePreflight, type ServicePreflightResult } from "../cloud/servicePreflight.ts";
import * as OrtresdProcess from "../ortresd/OrtresdProcess.ts";

const encodeAnswer = Schema.encodeEffect(Schema.fromJsonString(Schema.Unknown));

export const servicePreflightCommand = Command.make("__service-preflight", {
  databasePath: Flag.String("database-path"),
  launcherProtocol: Flag.Int("launcher-protocol"),
}).pipe(
  Command.unlisted,
  Command.withHandler(
    Effect.fn("cli.servicePreflight")(function* ({ databasePath, launcherProtocol }) {
      const result = runServicePreflight({ databasePath, launcherProtocol });
      const problem = result.status === "ready" ? yield* OrtresdProcess.startProblem() : undefined;
      const answer: ServicePreflightResult =
        problem === undefined
          ? result
          : {
              status: "blocked",
              version: result.version,
              reason: `t3@${result.version} cannot start its Rust server on this machine (${problem}), which ${OrtresdProcess.SWITCH_ENV} asks for. The current version keeps running.`,
            };
      yield* Console.log(yield* encodeAnswer(answer));
    }),
  ),
);
