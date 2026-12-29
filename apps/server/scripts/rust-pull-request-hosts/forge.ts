import type { VcsProcessExitFailureKind } from "@ortres/contracts";
import type { SourceControlDriver } from "@ortres/source-control-core/server/driver";
import type { SourceControlProcessInput } from "@ortres/source-control-core/server/SourceControlHost";

export type Json = Record<string, unknown>;

export type Reply =
  | { readonly stdout: string; readonly stdoutTruncated?: boolean }
  | { readonly failureKind: VcsProcessExitFailureKind }
  /** What a command printed that ended in `exitCode`, for a forge that reads why. */
  | { readonly exitCode: number; readonly stdout: string; readonly stderr: string }
  /** A command that wrote and read files as well: what it found in them and left there. */
  | { readonly stdout: string; readonly files: { readonly in: unknown; readonly out: string } }
  /** There is no such command here. */
  | { readonly missing: true };

export interface HttpAsked {
  readonly method: string;
  readonly url: string;
  readonly headers: Readonly<Record<string, string>>;
  readonly body: string;
}

export interface HttpReply {
  readonly status: number;
  readonly reply: string;
  readonly replyHeaders?: Readonly<Record<string, string>>;
}

/** A sequence of calls to one provider, so that a case can show what the provider holds. */
export interface ForgeCase {
  readonly name: string;
  /** What the made-up host is like in this case, in the forge's own terms. */
  readonly world?: Json;
  readonly steps: ReadonlyArray<{ readonly method: string; readonly input: Json }>;
}

export interface Forge {
  readonly driver: SourceControlDriver;
  readonly run: (input: SourceControlProcessInput, world: Json) => Reply;
  /** For a host that is asked over HTTP rather than through a command. */
  readonly http?: (request: HttpAsked, world: Json) => HttpReply;
  /** The environment of the server; `home` is a temporary folder. */
  readonly environment?: (home: string) => Readonly<Record<string, string>>;
  /** Takes out of the recording what differs in every run. */
  readonly stable?: (text: string) => string;
  /** For a forge that asks in the background or several things at once. */
  readonly unordered?: boolean;
  readonly cases: ReadonlyArray<ForgeCase>;
}
