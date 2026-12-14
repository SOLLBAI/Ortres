import type { ProviderDriverKind } from "@ortres/contracts";
import { cn } from "~/lib/utils";
import { ProviderInstanceIcon } from "../chat/ProviderInstanceIcon";
import type { ProviderOption } from "./agentForm";
import { shortModelLabel } from "./workspaceChat";

/**
 * A member row's runtime: the provider's logo, then the model name. The logo stands in for the
 * provider's name, which is kept as its tooltip and accessible label, so the model fits.
 */
export function ProviderModelLabel({
  provider,
  model,
  className,
}: {
  provider?: ProviderOption | null | undefined;
  model: string;
  className?: string;
}) {
  const providerName = provider?.label.trim() ?? "";
  const driverKind: ProviderDriverKind | undefined = provider?.driverKind;
  return (
    <span className={cn("flex min-w-0 items-center gap-1", className)}>
      {driverKind === undefined ? null : (
        <span role="img" aria-label={providerName} className="inline-flex shrink-0 items-center">
          <ProviderInstanceIcon
            driverKind={driverKind}
            displayName={providerName}
            accentColor={provider?.accentColor}
            acpRegistryAgentId={provider?.acpRegistryAgentId}
            acpRegistryIconUrl={provider?.acpRegistryIconUrl}
            size="compact"
            iconClassName="size-3"
          />
        </span>
      )}
      <span className="min-w-0 truncate">{shortModelLabel(model)}</span>
    </span>
  );
}
