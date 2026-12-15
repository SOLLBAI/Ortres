import { useAtomValue } from "@effect/atom-react";
import { thrownErrorMessage } from "@ortres/client-runtime/errors";
import {
  readHostCredentialSettings,
  type SourceControlAppSignIn,
  type SourceControlDefinition,
} from "@ortres/client-runtime/source-control-clients";
import {
  allSourceControlAppRepositoryNames,
  groupSourceControlAppRepositories,
  isSourceControlRepositoryAuthorized,
  setSourceControlRepositoryAuthorized,
} from "@ortres/client-runtime/source-control-repositories";
import {
  isAtomCommandInterrupted,
  squashAtomCommandFailure,
} from "@ortres/client-runtime/state/runtime";
import { useGT } from "gt-react-native";
import { useState } from "react";
import { View } from "react-native";

import { AppActivityIndicator } from "../../../components/ui/AppActivityIndicator";
import { AppText as Text } from "../../../components/ui/AppText";
import { Button } from "../../../components/ui/Button";
import { m } from "../../../i18n/messages";
import { tryOpenExternalUrl } from "../../../lib/openExternalUrl";
import { useEnvironmentQuery } from "../../../state/query";
import { serverEnvironment } from "../../../state/server";
import { sourceControlEnvironment } from "../../../state/sourceControl";
import { useAtomCommand } from "../../../state/use-atom-command";
import type { SettingsTarget } from "../settings-environment-filter";
import { SettingsSection } from "./SettingsSection";
import { SettingsSwitchRow } from "./SettingsSwitchRow";

const EMPTY_AUTHORIZED: ReadonlyArray<string> = [];

/**
 * The repositories the signed-in forge app may read. Nothing is readable until one is checked, so
 * this is the reverse of sign-in: signing out or clearing the list hides the list's rows again.
 */
export function SourceControlRepositoryAccess(props: {
  readonly environment: SettingsTarget;
  readonly definition: SourceControlDefinition;
  readonly appSignIn: SourceControlAppSignIn;
  readonly disabled: boolean;
  readonly onSaved: () => void;
}) {
  const gt = useGT();
  const { environment } = props;
  const { environmentId } = environment;
  const settings = environment.serverConfig.settings;
  const host = (props.appSignIn.hosts[0] ?? "github.com").toLowerCase();
  const signedIn =
    (readHostCredentialSettings(settings, props.definition.kind).signIns[host] ?? "").length > 0;
  const authorized = settings.sourceControlAuthorizedRepositories[host] ?? EMPTY_AUTHORIZED;
  const canUpdate = useAtomValue(serverEnvironment.updateSettings.permissionAtom(environmentId));
  const repositories = useEnvironmentQuery(
    signedIn
      ? sourceControlEnvironment.appRepositories({
          environmentId,
          input: { provider: props.definition.kind, host },
        })
      : null,
  );
  const updateSettings = useAtomCommand(serverEnvironment.updateSettings, {
    label: "save repository access",
  });
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);
  const disabled = props.disabled || !canUpdate || saving;

  if (!signedIn) return null;

  const groups = groupSourceControlAppRepositories(repositories.data?.repositories ?? []);

  const save = async (next: ReadonlyArray<string>) => {
    setSaving(true);
    setSaveError(null);
    const result = await updateSettings({
      environmentId,
      input: {
        patch: { sourceControlAuthorizedRepositories: { [host]: next } },
      },
    });
    setSaving(false);
    if (result._tag === "Success") {
      repositories.refresh();
      props.onSaved();
      return;
    }
    if (!isAtomCommandInterrupted(result)) {
      setSaveError(
        thrownErrorMessage(squashAtomCommandFailure(result), m) ??
          gt("The settings could not be saved."),
      );
    }
  };

  return (
    <SettingsSection
      title={gt("Repositories")}
      footer={gt("Choose the repositories Ortres may read pull requests from.")}
    >
      {repositories.isPending && repositories.data === null ? (
        <View className="items-center p-4">
          <AppActivityIndicator colorClassName="accent-icon" />
        </View>
      ) : repositories.error !== null ? (
        <View className="gap-2 p-4">
          <Text selectable className="text-sm text-foreground-muted">
            {repositories.error}
          </Text>
          <Button
            label={gt("Retry")}
            tone="secondary"
            size="compact"
            onPress={repositories.refresh}
          />
        </View>
      ) : groups.length === 0 ? (
        <View className="gap-2 p-4">
          <Text className="text-sm text-foreground-muted">{gt("No repositories")}</Text>
          <View className="flex-row flex-wrap justify-end gap-2">
            <Button
              label={gt("Install")}
              tone="text"
              size="compact"
              onPress={() => void tryOpenExternalUrl(props.appSignIn.installUrl, "provider-auth")}
            />
            <Button
              label={gt("Refresh")}
              tone="secondary"
              size="compact"
              onPress={repositories.refresh}
            />
          </View>
        </View>
      ) : (
        <>
          <View className="flex-row justify-end gap-1 px-4 py-2">
            <Button
              label={gt("Select all")}
              tone="text"
              size="compact"
              disabled={disabled}
              onPress={() =>
                void save(allSourceControlAppRepositoryNames(repositories.data?.repositories ?? []))
              }
            />
            <Button
              label={gt("Clear")}
              tone="text"
              size="compact"
              disabled={disabled}
              onPress={() => void save([])}
            />
          </View>
          {groups.map((group) => (
            <View key={group.account}>
              <Text className="px-4 pt-2 pb-1 text-2xs font-t3-bold tracking-[0.8px] uppercase text-foreground-muted">
                {group.account}
              </Text>
              {group.repositories.map((repository) => (
                <SettingsSwitchRow
                  key={repository.nameWithOwner}
                  label={repository.nameWithOwner}
                  subtitle={repository.private ? gt("Private") : undefined}
                  value={isSourceControlRepositoryAuthorized(authorized, repository.nameWithOwner)}
                  disabled={disabled}
                  onValueChange={(allowed) =>
                    void save(
                      setSourceControlRepositoryAuthorized(
                        authorized,
                        repository.nameWithOwner,
                        allowed,
                      ),
                    )
                  }
                />
              ))}
            </View>
          ))}
        </>
      )}
      {saveError === null ? null : (
        <Text selectable className="px-4 pb-2 text-xs text-danger-foreground">
          {saveError}
        </Text>
      )}
    </SettingsSection>
  );
}
