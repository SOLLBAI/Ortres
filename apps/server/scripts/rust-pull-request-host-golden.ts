// @effect-diagnostics nodeBuiltinImport:off globalConsole:off effectFnOpportunity:off - Records what the real pull request provider of a forge answers over a made-up host, for ortresd's adapter of that forge.
import { goldenHome } from "./rust-golden-home.ts";

import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { VcsProcessExitError, VcsProcessSpawnError } from "@ortres/contracts";
import * as FeatureFlags from "@ortres/shared/FeatureFlags";
import * as HostProcess from "@ortres/shared/HostProcess";
import type * as SourceControlHost from "@ortres/source-control-core/server/SourceControlHost";
import * as SourceControlRateLimit from "@ortres/source-control-core/server/SourceControlRateLimit";
import * as TestSourceControlHost from "@ortres/source-control-testing/TestSourceControlHost";
import * as ConfigProvider from "effect/ConfigProvider";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Logger from "effect/Logger";
import * as PlatformError from "effect/PlatformError";
import * as Result from "effect/Result";
import { HttpClient, HttpClientResponse } from "effect/http";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";

import { azureDevOps } from "./rust-pull-request-hosts/azure-devops.ts";
import { bitbucket } from "./rust-pull-request-hosts/bitbucket.ts";
import { cursorOrigin } from "./rust-pull-request-hosts/cursor-origin.ts";
import type { Forge, ForgeCase, HttpAsked, Json } from "./rust-pull-request-hosts/forge.ts";
import { forgejo } from "./rust-pull-request-hosts/forgejo.ts";
import { gitcafe } from "./rust-pull-request-hosts/gitcafe.ts";
import { gitlab } from "./rust-pull-request-hosts/gitlab.ts";
import { answerHttps } from "./rust-pull-request-hosts/https.ts";
import { tanstackSource } from "./rust-pull-request-hosts/tanstack-source.ts";

const forges: Readonly<Record<string, Forge>> = {
  "azure-devops": azureDevOps,
  bitbucket,
  "cursor-origin": cursorOrigin,
  forgejo,
  gitcafe,
  gitlab,
  "tanstack-source": tanstackSource,
};

const [name, target] = process.argv.slice(2);
const forge = forges[name ?? ""];
if (forge === undefined || target === undefined) {
  throw new Error(
    `Usage: rust-pull-request-host-golden.ts <${Object.keys(forges).join("|")}> <output.json>`,
  );
}

const wire = (value: unknown): unknown =>
  value === undefined
    ? null
    : JSON.parse(
        JSON.stringify(value, (_, held: unknown) =>
          held instanceof Map ? Object.fromEntries(held) : held,
        ),
      );

/** `forge.http` over the web; a host that has none must not ask. */
const answers = (heard: (call: Json) => void, world: Json) => (request: HttpAsked) => {
  const asked = {
    ...request,
    headers: Object.fromEntries(
      Object.entries(request.headers).filter(([header]) => !tracing.has(header)),
    ),
  };
  if (forge.http === undefined) throw new Error(`Unexpected ${asked.method} ${asked.url}`);
  const reply = forge.http(asked, world);
  heard({ ...asked, ...reply });
  return reply;
};
const http = (answer: ReturnType<typeof answers>) =>
  HttpClient.make((request, url) =>
    Effect.sync(() => {
      const bytes = request.body._tag === "Uint8Array" ? request.body.body : new Uint8Array();
      const reply = answer({
        method: request.method,
        url: url.toString(),
        headers: { ...request.headers },
        body: new TextDecoder().decode(bytes),
      });
      return HttpClientResponse.fromWeb(
        request,
        new Response(reply.reply === "" ? null : reply.reply, {
          status: reply.status,
          headers: reply.replyHeaders ?? {},
        }),
      );
    }),
  );
const tracing = new Set(["b3", "traceparent"]);

const environment = { ...forge.environment?.(goldenHome) };

const services = (
  host: Layer.Layer<SourceControlHost.SourceControlHost>,
  client: HttpClient.HttpClient,
) =>
  Layer.mergeAll(
    host,
    NodeServices.layer,
    NodeCrypto.layer,
    SourceControlRateLimit.layer,
    FeatureFlags.layerTest(),
    Layer.succeed(HttpClient.HttpClient, client),
    Layer.succeed(HostProcess.Environment, environment),
    Layer.succeed(HostProcess.Platform, "linux"),
    Layer.succeed(HostProcess.HomeDirectory, "/home/ada"),
    Layer.succeed(HostProcess.WorkingDirectory, "/server"),
    ConfigProvider.layer(ConfigProvider.fromEnv({ env: environment })),
  );

type Method = (input: Json) => Effect.Effect<unknown, Json>;

const record = Effect.fn("record")(function* (recorded: ForgeCase) {
  let calls: Array<Json> = [];
  const host = TestSourceControlHost.layer({
    process: {
      run: (input) => {
        const { operation, command, args, cwd, stdin, env, maxOutputBytes, timeoutMs } = input;
        const call = wire({ command, args, cwd, stdin, env, maxOutputBytes, timeoutMs }) as Json;
        const reply = forge.run(input, recorded.world ?? {});
        calls.push({ ...call, ...reply });
        const context = { operation, command, cwd, argumentCount: args.length };
        if ("failureKind" in reply)
          return Effect.fail(
            new VcsProcessExitError({
              operation,
              command,
              cwd,
              exitCode: 1,
              detail: "made up",
              failureKind: reply.failureKind,
            }),
          );
        if ("missing" in reply)
          return Effect.fail(
            new VcsProcessSpawnError({
              ...context,
              cause: PlatformError.systemError({
                _tag: "NotFound",
                module: "ChildProcess",
                method: "spawn",
                pathOrDescriptor: command,
              }),
            }),
          );
        if ("exitCode" in reply) {
          const { exitCode, stdout, stderr } = reply;
          if (exitCode !== 0 && input.allowNonZeroExit !== true)
            return Effect.fail(
              VcsProcessExitError.fromProcessExit(
                context,
                { exitCode, stderr, stderrTruncated: false },
                input.classifyFailure?.(stderr) ?? "command-failed",
                input.notFoundDetail === undefined
                  ? undefined
                  : { notFoundDetail: input.notFoundDetail },
              ),
            );
          return Effect.succeed(
            TestSourceControlHost.processOutput(stdout, {
              stderr,
              exitCode: ChildProcessSpawner.ExitCode(exitCode),
            }),
          );
        }
        return Effect.succeed({
          ...TestSourceControlHost.processOutput(reply.stdout),
          stdoutTruncated: "stdoutTruncated" in reply && reply.stdoutTruncated === true,
        });
      },
    },
  });
  const run = Effect.gen(function* () {
    const { pullRequests } = yield* forge.driver.make;
    const provider = pullRequests as unknown as Readonly<Record<string, Method>>;
    const steps: Array<Json> = [];
    for (const step of recorded.steps) {
      const result = yield* Effect.result(provider[step.method]!(step.input));
      const answer = Result.isSuccess(result)
        ? { answer: wire(result.success) }
        : {
            error: {
              provider: result.failure.provider,
              operation: result.failure.operation,
              reason: result.failure.reason,
              detail: result.failure.detail,
              retryAt: result.failure.retryAt,
              accessHint: result.failure.accessHint,
            },
          };
      if (forge.unordered === true) {
        yield* Effect.sleep("30 millis");
        calls.sort((left, right) => (order(left) < order(right) ? -1 : 1));
      }
      steps.push({ ...step, ...answer, calls });
      calls = [];
    }
    return { name: recorded.name, steps };
  });
  const answer = answers((call) => calls.push(call), recorded.world ?? {});
  answerHttps(answer);
  return yield* run.pipe(Effect.scoped, Effect.provide(services(host, http(answer))));
});

const order = (call: Json) => JSON.stringify([call.command, call.args, call.method, call.url]);

const servedHosts = ["bitbucket.org", "git.example.test", "github.com", "source.tanstack.com"];

const describe = Effect.gen(function* () {
  const { pullRequests } = yield* forge.driver.make;
  const provider = pullRequests as unknown as Json;
  return {
    capabilities: wire(provider.capabilities),
    unavailableRequirement: wire(provider.unavailableRequirement),
    readsPublicHostWithoutCheckout: provider.readsPublicHostWithoutCheckout === true,
    servesHost: Object.fromEntries(
      servedHosts.map((host) => [host, pullRequests?.servesHost?.(host) ?? true]),
    ),
    methods: Object.keys(provider)
      .filter((key) => typeof provider[key] === "function")
      .toSorted(),
  };
}).pipe(
  Effect.scoped,
  Effect.provide(services(TestSourceControlHost.layer(), http(answers(() => {}, {})))),
);

const golden = await Effect.runPromise(
  Effect.all({
    provider: describe,
    cases: Effect.forEach(forge.cases, record),
  }).pipe(Effect.provide(Logger.layer([]))),
);
const output = NodePath.resolve(target);
NodeFS.mkdirSync(NodePath.dirname(output), { recursive: true });
const stable = forge.stable ?? ((text: string) => text);
NodeFS.writeFileSync(output, stable(`${JSON.stringify(golden, undefined, 2)}\n`));
