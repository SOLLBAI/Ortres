// Runs claudeRuntimeQueryPolicyForRuntimePolicy (ClaudeAdapterV2.ts) over a grid of runtime
// policies and bypass availabilities; one JSON line per case.
const src = process.env.ORTRES_SRC!;
const mod = await import(src + "orchestration-v2/Adapters/ClaudeAdapterV2.ts");
const sandboxes: Array<unknown> = [
  undefined,
  { type: "readOnly" },
  { type: "readOnly", access: { type: "fullAccess" } },
  { type: "readOnly", access: { type: "restricted" } },
  { type: "workspaceWrite", writableRoots: [] },
  { type: "dangerFullAccess" },
  { type: "externalSandbox" },
  { type: "bogus" },
];
const availabilities = [
  undefined,
  { bypassDisabled: true, autoDisabled: false },
  { bypassDisabled: true, autoDisabled: true },
];
for (const interactionMode of ["default", "plan"])
  for (const approvalPolicy of [undefined, "never", "on-request", "untrusted"])
    for (const runtimeMode of ["approval-required", "auto-accept-edits", "auto", "full-access"])
      for (const sandboxPolicy of sandboxes)
        for (const availability of availabilities) {
          const runtimePolicy = {
            cwd: null,
            interactionMode,
            runtimeMode,
            ...(approvalPolicy === undefined ? {} : { approvalPolicy }),
            ...(sandboxPolicy === undefined ? {} : { sandboxPolicy }),
          };
          const output =
            availability === undefined
              ? mod.claudeRuntimeQueryPolicyForRuntimePolicy(runtimePolicy)
              : mod.claudeRuntimeQueryPolicyForRuntimePolicy(runtimePolicy, availability);
          process.stdout.write(
            JSON.stringify({ runtimePolicy, ...(availability === undefined ? {} : { availability }), output }) + "\n",
          );
        }
