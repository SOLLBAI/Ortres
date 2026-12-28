import { DatabaseReclaimError, DatabaseStorageStatus } from "@ortres/contracts";
import * as Schema from "effect/Schema";
import { Rpc, RpcGroup } from "effect/rpc";

/** The database maintenance ortresd runs: see OrtresdDatabaseStorage.ts. */
export class OrtresdDatabaseStorageRpcs extends RpcGroup.make(
  // Starts the maintenance there. It defers when the database is this server's.
  Rpc.make("internal.databaseStorage.activate", {
    payload: {
      baseDir: Schema.String,
      dbPath: Schema.String,
      compactCommand: Schema.String,
      canRestart: Schema.Boolean,
    },
    success: Schema.Null,
  }),
  Rpc.make("internal.databaseStorage.status", {
    success: Schema.NullOr(DatabaseStorageStatus),
    stream: true,
  }),
  Rpc.make("internal.databaseStorage.requestReclaim", {
    success: Schema.Null,
    error: DatabaseReclaimError,
  }),
) {}
