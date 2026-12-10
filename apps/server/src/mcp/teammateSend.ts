import * as Effect from "effect/Effect";
import * as Option from "effect/Option";

import * as TeamWorkspaceService from "../team/TeamWorkspaceService.ts";
import { memberForThread, parseTeamDocument } from "../team/teamDocument.ts";
import { readCaller } from "./threadAccess.ts";

/**
 * A member's message into a teammate's session starts a run the team chat does not track, so the
 * hand-offs and queue changes it makes are lost. Teammates talk through the team chat instead.
 */
export const teammateSendRefusal = Effect.fn("mcp.teammateSendRefusal")(
  function* (threadId: string) {
    const caller = yield* readCaller();
    if (caller.caller === undefined) return null;
    const store = yield* Effect.serviceOption(TeamWorkspaceService.TeamWorkspaceService);
    if (Option.isNone(store)) return null;
    const result = yield* store.value.get({ projectId: caller.caller.projectId });
    const doc = parseTeamDocument(result.state);
    if (doc === null) return null;
    const member = memberForThread(doc, caller.caller.id);
    if (member === null) return null;
    const teammate = doc.agents.find(
      (agent) => agent.threadId === threadId && agent.groupId === member.group.id,
    );
    if (teammate === undefined || teammate.id === member.agent.id) return null;
    return `Not sent: ${teammate.name} is on your team, and teammates reach each other through the team chat. Hand it work with team_handoff (along the team's workflow links), or put what it should know in your answer: that goes back through the team chat when your turn ends.`;
  },
  Effect.orElseSucceed(() => null),
);
