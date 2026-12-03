import { useEffect } from "react";

import { takeBootProviderRefreshTargets } from "~/state/bootProviderRefresh";
import { useEnvironments } from "~/state/environments";
import { serverEnvironment } from "~/state/server";
import { useAtomCommand } from "~/state/use-atom-command";

/**
 * A reload keeps the server, and its discovery snapshot, from the previous
 * session. Re-discover each connected harness once per page load through the
 * provider refresh action's path, so config changed outside the app (models,
 * skills, MCP servers, tools) shows up without an app restart.
 */
export function BootProviderRefresh() {
  const { environments } = useEnvironments();
  const refreshProviders = useAtomCommand(serverEnvironment.refreshProviders, {
    reportFailure: false,
  });
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- re-reads each harness's config from the host once per page load
  useEffect(() => {
    for (const environmentId of takeBootProviderRefreshTargets(environments)) {
      void refreshProviders({ environmentId, input: { refreshModels: true } });
    }
  }, [environments, refreshProviders]);
  return null;
}
