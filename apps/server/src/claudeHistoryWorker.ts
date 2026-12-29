import {
  forkSession,
  getSessionMessages,
  getSubagentMessages,
  resolveSettings,
} from "@anthropic-ai/claude-agent-sdk";
import * as Schema from "effect/Schema";

// Bundled import.meta.main is always true; imports must have no side effects.
const decodeHistoryOptions = Schema.decodeSync(
  Schema.fromJsonString(
    Schema.Struct({
      dir: Schema.optionalKey(Schema.String),
      includeSystemMessages: Schema.optionalKey(Schema.Boolean),
      upToMessageId: Schema.optionalKey(Schema.String),
    }),
  ),
);

const decodeSubagentOptions = Schema.decodeSync(
  Schema.fromJsonString(
    Schema.Struct({
      agentId: Schema.String,
      dir: Schema.optionalKey(Schema.String),
      limit: Schema.optionalKey(Schema.Int),
    }),
  ),
);

const decodeSettingsOptions = Schema.decodeSync(
  Schema.fromJsonString(
    Schema.Struct({
      cwd: Schema.optionalKey(Schema.String),
      settingSources: Schema.mutable(Schema.Array(Schema.Literals(["user", "project", "local"]))),
      serverManagedSettings: Schema.optionalKey(Schema.Record(Schema.String, Schema.Unknown)),
    }),
  ),
);

async function forkWithHead(sessionId: string, rawOptions: string) {
  const options = decodeHistoryOptions(rawOptions);
  const forked = await forkSession(sessionId, options);
  const headMessageId = await getSessionMessages(forked.sessionId, options)
    .then((messages) => messages.at(-1)?.uuid)
    .catch(() => undefined);
  return headMessageId === undefined ? forked : { ...forked, headMessageId };
}

/** Reads the SDK's own `process.env`, so a session under another config folder needs the worker. */
export async function runClaudeHistoryOperation(
  method: string | undefined,
  sessionId: string,
  rawOptions: string,
) {
  switch (method) {
    case "getSessionMessages":
      return getSessionMessages(sessionId, decodeHistoryOptions(rawOptions));
    case "forkSession":
      return forkWithHead(sessionId, rawOptions);
    // ortresd has no SDK, so it reads subagents and settings here too.
    case "getSubagentMessages": {
      const { agentId, ...options } = decodeSubagentOptions(rawOptions);
      return getSubagentMessages(sessionId, agentId, options);
    }
    case "resolveSettings": {
      const { effective, sources } = await resolveSettings(decodeSettingsOptions(rawOptions));
      return { effective, sources };
    }
    default:
      throw new Error("Unknown Claude history operation.");
  }
}

export async function runClaudeHistoryWorker(
  method: string | undefined,
  sessionId: string | undefined,
  rawOptions: string | undefined,
): Promise<void> {
  if (!sessionId) throw new Error("Claude history session id is required.");
  const result = await runClaudeHistoryOperation(method, sessionId, rawOptions ?? "{}");
  process.stdout.write(JSON.stringify(result));
}
