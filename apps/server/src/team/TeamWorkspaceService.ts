import {
  type ProjectId,
  TeamWorkspaceError,
  type TeamWorkspaceGetInput,
  type TeamWorkspaceResult,
  type TeamWorkspaceSaveInput,
} from "@t3tools/contracts";
import * as Context from "effect/Context";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as SqlClient from "effect/sql/SqlClient";

type TeamWorkspaceRow = {
  state_json: string;
  updated_at: string;
};

const nowIso = Effect.map(DateTime.now, DateTime.formatIso);

const failure = (message: string, projectId: ProjectId, cause: unknown) =>
  TeamWorkspaceError.make({
    message,
    projectId,
    ...(cause === undefined ? {} : { cause }),
  });

export class TeamWorkspaceService extends Context.Service<
  TeamWorkspaceService,
  {
    readonly get: (
      input: TeamWorkspaceGetInput,
    ) => Effect.Effect<TeamWorkspaceResult, TeamWorkspaceError>;
    readonly save: (
      input: TeamWorkspaceSaveInput,
    ) => Effect.Effect<TeamWorkspaceResult, TeamWorkspaceError>;
  }
>()("t3/team/TeamWorkspaceService") {}

export const layer = Layer.effect(
  TeamWorkspaceService,
  Effect.gen(function* () {
    const sql = yield* SqlClient.SqlClient;

    const get = Effect.fn("TeamWorkspaceService.get")(function* (input: TeamWorkspaceGetInput) {
      const rows = yield* sql<TeamWorkspaceRow>`
        SELECT state_json, updated_at
        FROM agent_team_workspaces
        WHERE project_id = ${input.projectId}
      `.pipe(
        Effect.mapError((cause) =>
          failure("The team workspace could not be read.", input.projectId, cause),
        ),
      );
      const row = rows[0];
      return row === undefined
        ? { state: null, updatedAt: null }
        : { state: row.state_json, updatedAt: row.updated_at };
    });

    const save = Effect.fn("TeamWorkspaceService.save")(function* (input: TeamWorkspaceSaveInput) {
      const timestamp = yield* nowIso;
      yield* sql`
        INSERT INTO agent_team_workspaces (project_id, state_json, updated_at)
        VALUES (${input.projectId}, ${input.state}, ${timestamp})
        ON CONFLICT(project_id) DO UPDATE SET
          state_json = excluded.state_json,
          updated_at = excluded.updated_at
      `.pipe(
        Effect.mapError((cause) =>
          failure("The team workspace could not be saved.", input.projectId, cause),
        ),
      );
      return { state: input.state, updatedAt: timestamp };
    });

    return { get, save };
  }),
);
