import {
  EnvironmentId,
  ExecutionEnvironmentCapabilities,
  OrchestratorMcpEnvironmentLinkInput,
  OrchestratorMcpEnvironmentLinkResult,
  OrchestratorMcpFailure,
  PeerLink,
  PeerLinkCreateInput,
  PeerLinkError,
  PeerLinkRequestAnswerInput,
  PeerLinkRequestError,
  PeerLinkSummary,
  ProviderInstanceId,
  ThreadId,
} from "@ortres/contracts";
import * as Schema from "effect/Schema";
import { Rpc, RpcGroup } from "effect/rpc";

const OnLink = { environmentId: EnvironmentId };

/** The linked environments ortresd keeps: see OrtresdPeerLinks.ts. */
export class OrtresdPeerLinksRpcs extends RpcGroup.make(
  // Makes ortresd the owner of the links. It defers when the database is this server's.
  Rpc.make("internal.peerLinks.activate", {
    payload: {
      environmentId: EnvironmentId,
      label: Schema.String,
      secretsDir: Schema.String,
      settingsPath: Schema.String,
      managedPolicy: Schema.Boolean,
    },
    success: Schema.Null,
  }),
  Rpc.make("internal.peerLinks.list", {
    payload: {},
    success: Schema.Struct({ links: Schema.Array(PeerLinkSummary) }),
    error: PeerLinkError,
  }),
  Rpc.make("internal.peerLinks.link", {
    // Holds the pairing code: never log it.
    payload: PeerLinkCreateInput,
    success: PeerLink,
    error: PeerLinkError,
  }),
  Rpc.make("internal.peerLinks.unlink", {
    payload: OnLink,
    success: Schema.Struct({ removed: Schema.Boolean, endedThere: Schema.Boolean }),
    error: PeerLinkError,
  }),
  Rpc.make("internal.peerLinks.resolve", {
    payload: OnLink,
    // Holds the link's token: never log it.
    success: Schema.Struct({
      link: PeerLink,
      url: Schema.String,
      token: Schema.String,
      capabilities: ExecutionEnvironmentCapabilities,
    }),
    error: PeerLinkError,
  }),
  Rpc.make("internal.peerLinks.recordOutcome", {
    payload: { ...OnLink, error: Schema.NullOr(Schema.String) },
    success: Schema.Null,
  }),
  Rpc.make("internal.peerLinks.recordExpiry", {
    payload: { ...OnLink, expiresAt: Schema.DateTimeUtc },
    success: Schema.Null,
  }),
  Rpc.make("internal.peerLinks.request", {
    payload: {
      asker: Schema.Struct({
        threadId: ThreadId,
        providerInstanceId: ProviderInstanceId,
        requestNamespace: Schema.String,
      }),
      input: OrchestratorMcpEnvironmentLinkInput,
    },
    success: OrchestratorMcpEnvironmentLinkResult,
    error: OrchestratorMcpFailure,
  }),
  Rpc.make("internal.peerLinks.answerRequest", {
    // May hold a pairing code: never log it.
    payload: PeerLinkRequestAnswerInput,
    success: Schema.Null,
    error: PeerLinkRequestError,
  }),
) {}
