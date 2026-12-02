import { useAtomValue } from "@effect/atom-react";
import {
  AGENT_PROFILE_DESCRIPTION_MAX_LENGTH,
  AGENT_PROFILE_INSTRUCTIONS_MAX_LENGTH,
  AGENT_PROFILE_MAX_COUNT,
  AGENT_PROFILE_NAME_MAX_LENGTH,
  type AgentProfile,
  type AgentProfileIssue,
  type AgentProfileIssueReason,
  type EnvironmentId,
  type ProviderInteractionMode,
  type RuntimeMode,
  resolveEnvironmentMachineKind,
} from "@t3tools/contracts";
import {
  type AtomCommandResult,
  isAtomCommandInterrupted,
  squashAtomCommandFailure,
} from "@t3tools/client-runtime/state/runtime";
import {
  ChevronDownIcon,
  MoreHorizontalIcon,
  PencilIcon,
  PlusIcon,
  UserRoundIcon,
  Trash2Icon,
  ArchiveIcon,
  ArchiveRestoreIcon,
} from "lucide-react";
import { type ReactNode, useState } from "react";
import { msg, T, useGT, useMessages } from "gt-react";

import { requestConfirmDialog } from "../../confirmDialog";
import { serverEnvironment } from "../../state/server";
import { useEnvironmentQuery } from "../../state/query";
import { useAtomCommand } from "../../state/use-atom-command";
import { runtimeModeConfig, runtimeModeOptions } from "../chat/runtimeModeConfig";
import { EnvironmentMachineIcon } from "../EnvironmentMachineIcon";
import { Badge } from "../ui/badge";
import { Button } from "../ui/button";
import { Collapsible, CollapsiblePanel, CollapsibleTrigger } from "../ui/collapsible";
import {
  Dialog,
  DialogClose,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogPanel,
  DialogPopup,
  DialogTitle,
} from "../ui/dialog";
import { Empty, EmptyDescription, EmptyHeader, EmptyMedia, EmptyTitle } from "../ui/empty";
import { Input } from "../ui/input";
import { Label } from "../ui/label";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "../ui/menu";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
import { Textarea } from "../ui/textarea";
import { stackedThreadToast, toastManager } from "../ui/toast";
import {
  AGENT_PROFILE_ICON_MAX_LENGTH,
  EMPTY_AGENT_PROFILE_DRAFT,
  agentProfileDraftProblem,
  draftToFields,
  profileToDraft,
  splitAgentProfiles,
  type AgentProfileDraft,
} from "./agentProfilesSettings.logic";
import { SettingsPageContainer, SettingsRow, SettingsSection } from "./settingsLayout";
import { useSettingsScope } from "./SettingsScopeContext";
import { useSearchableSetting } from "./settingsSearch";

const INHERIT = "inherit";

const INTERACTION_MODE_LABELS: Record<ProviderInteractionMode, string> = {
  default: msg("Default", { $context: "interaction mode" }),
  plan: msg("Plan", { $context: "interaction mode" }),
};

const ISSUE_REASON_LABELS: Record<AgentProfileIssueReason, string> = {
  unreadable: msg("The file could not be read."),
  "too-large": msg("The file is too large."),
  invalid: msg("The file is not a valid profile."),
  "retired-id": msg("This id belonged to a deleted profile and cannot be reused."),
};

function failureMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function Field({
  label,
  hint,
  htmlFor,
  children,
}: {
  label: string;
  hint?: string;
  htmlFor?: string;
  children: ReactNode;
}) {
  return (
    <div className="space-y-1.5">
      <Label className="flex items-baseline justify-between" htmlFor={htmlFor}>
        <span>{label}</span>
        {hint ? (
          <span className="font-normal text-2xs text-muted-foreground/80">{hint}</span>
        ) : null}
      </Label>
      {children}
    </div>
  );
}

export function AgentProfilesSettings() {
  const setting = useSearchableSetting();
  const { environments, connectedEnvironments, environment } = useSettingsScope();
  const [editor, setEditor] = useState<{
    environmentId: EnvironmentId;
    profile: AgentProfile | null;
  } | null>(null);
  const creationEnvironment = environment ?? connectedEnvironments[0];
  const canCreate = useAtomValue(
    serverEnvironment.createAgentProfile.permissionAtom(
      creationEnvironment?.environmentId ?? ("" as EnvironmentId),
    ),
  );
  return (
    <SettingsPageContainer>
      <SettingsSection
        {...setting("agent-profiles")}
        variant="plain"
        headerAction={
          <Button
            size="xs"
            variant="ghost-muted"
            disabled={!creationEnvironment || !canCreate}
            onClick={() =>
              creationEnvironment &&
              setEditor({ environmentId: creationEnvironment.environmentId, profile: null })
            }
          >
            <PlusIcon className="size-3" />
            <T>New profile</T>
          </Button>
        }
      >
        {environments.length === 0 ? (
          <Empty>
            <EmptyHeader>
              <EmptyMedia variant="icon">
                <UserRoundIcon />
              </EmptyMedia>
              <EmptyTitle>
                <T>No environments available</T>
              </EmptyTitle>
              <EmptyDescription>
                <T>Connect an environment to manage agent profiles.</T>
              </EmptyDescription>
            </EmptyHeader>
          </Empty>
        ) : (
          <div className="space-y-8">
            <p className="px-3 text-xs text-muted-foreground sm:px-4">
              <T>
                Instructions apply on Codex, Claude and ACP agents; other providers ignore them.
              </T>
            </p>
            {environments.map((entry) => (
              <AgentProfilesEnvironmentSection
                key={entry.environmentId}
                environmentId={entry.environmentId}
                label={entry.label}
                connected={entry.connection.phase === "connected" && entry.serverConfig !== null}
                machineKind={resolveEnvironmentMachineKind(entry.serverConfig)}
                showTitle={environments.length > 1}
                onEdit={(profile) => setEditor({ environmentId: entry.environmentId, profile })}
              />
            ))}
          </div>
        )}
      </SettingsSection>
      {editor ? (
        <AgentProfileEditorDialog
          key={`${editor.environmentId}:${editor.profile?.id ?? "new"}`}
          environmentId={editor.environmentId}
          profile={editor.profile}
          onClose={() => setEditor(null)}
        />
      ) : null}
    </SettingsPageContainer>
  );
}

function AgentProfilesEnvironmentSection({
  environmentId,
  label,
  connected,
  machineKind,
  showTitle,
  onEdit,
}: {
  readonly environmentId: EnvironmentId;
  readonly label: string;
  readonly connected: boolean;
  readonly machineKind: ReturnType<typeof resolveEnvironmentMachineKind>;
  readonly showTitle: boolean;
  readonly onEdit: (profile: AgentProfile | null) => void;
}) {
  const gt = useGT();
  const messages = useMessages();
  const query = useEnvironmentQuery(
    connected ? serverEnvironment.agentProfilesLive({ environmentId, input: {} }) : null,
    messages,
  );
  const canManage = useAtomValue(
    serverEnvironment.createAgentProfile.permissionAtom(environmentId),
  );
  const [archivedOpen, setArchivedOpen] = useState(false);
  const data = query.data;
  const { active, archived } = splitAgentProfiles(data?.profiles ?? []);
  const fileCount = (data?.profiles.length ?? 0) + (data?.issues.length ?? 0);
  return (
    <SettingsSection
      title={label}
      hideTitle={!showTitle}
      icon={<EnvironmentMachineIcon kind={machineKind} className="size-3.5" />}
    >
      {!connected ? (
        <SettingsRow
          title={gt("Environment disconnected")}
          description={gt("Reconnect {label} to view its agent profiles.", { label })}
        />
      ) : query.error && !data ? (
        <SettingsRow title={gt("Could not load agent profiles")} description={query.error} />
      ) : !data ? (
        <SettingsRow title={gt("Loading agent profiles…")} role="status" />
      ) : (
        <>
          {data.profiles.length === 0 ? (
            <div className="px-3 py-6 sm:px-4">
              <Empty>
                <EmptyHeader>
                  <EmptyMedia variant="icon">
                    <UserRoundIcon />
                  </EmptyMedia>
                  <EmptyTitle>
                    <T>No agent profiles</T>
                  </EmptyTitle>
                  <EmptyDescription>
                    <T>A profile bundles instructions and defaults you can start a thread with.</T>
                  </EmptyDescription>
                </EmptyHeader>
                <Button size="sm" disabled={!canManage} onClick={() => onEdit(null)}>
                  <PlusIcon />
                  <T>New profile</T>
                </Button>
              </Empty>
            </div>
          ) : (
            active.map((profile) => (
              <AgentProfileRow
                key={profile.id}
                environmentId={environmentId}
                profile={profile}
                canManage={canManage}
                onEdit={() => onEdit(profile)}
              />
            ))
          )}
          {archived.length > 0 ? (
            <Collapsible open={archivedOpen} onOpenChange={setArchivedOpen}>
              <CollapsibleTrigger className="flex w-full items-center gap-2 px-3 py-2.5 text-left text-xs text-muted-foreground sm:px-4">
                <ChevronDownIcon className={archivedOpen ? "size-3.5" : "size-3.5 -rotate-90"} />
                {gt("Archived ({count})", { count: archived.length })}
              </CollapsibleTrigger>
              <CollapsiblePanel>
                {archived.map((profile) => (
                  <AgentProfileRow
                    key={profile.id}
                    environmentId={environmentId}
                    profile={profile}
                    canManage={canManage}
                    onEdit={() => onEdit(profile)}
                  />
                ))}
              </CollapsiblePanel>
            </Collapsible>
          ) : null}
          {data.issues.map((issue) => (
            <AgentProfileIssueRow
              key={issue.id}
              environmentId={environmentId}
              issue={issue}
              canManage={canManage}
            />
          ))}
          <div className="space-y-1 px-3 py-2.5 text-xs text-muted-foreground sm:px-4">
            <p>
              {gt("Profiles are stored as files in {directory}.", { directory: data.directory })}
            </p>
            <p>
              {gt("{count} of {max} profile files used, including archived and unreadable ones.", {
                count: fileCount,
                max: AGENT_PROFILE_MAX_COUNT,
              })}
            </p>
          </div>
        </>
      )}
    </SettingsSection>
  );
}

function useProfileActions(environmentId: EnvironmentId) {
  const gt = useGT();
  const [busy, setBusy] = useState(false);
  const setArchived = useAtomCommand(serverEnvironment.setAgentProfileArchived, {
    label: "agent profile archive",
    reportFailure: false,
  });
  const remove = useAtomCommand(serverEnvironment.deleteAgentProfile, {
    label: "agent profile delete",
    reportFailure: false,
  });
  const run = async (action: () => Promise<AtomCommandResult<unknown, unknown>>, title: string) => {
    if (busy) return;
    setBusy(true);
    const result = await action();
    setBusy(false);
    if (result._tag === "Failure" && !isAtomCommandInterrupted(result)) {
      toastManager.add(
        stackedThreadToast({
          type: "error",
          title,
          description: failureMessage(squashAtomCommandFailure(result)),
        }),
      );
    }
  };
  const confirmDelete = async (name: string) =>
    (await requestConfirmDialog(
      `${gt('Delete "{name}"?', { name })}\n${gt("This cannot be undone. Its id is never reused.")}`,
      { variant: "destructive" },
    )) ?? false;
  return {
    busy,
    archive: (id: AgentProfile["id"], archived: boolean) =>
      run(
        () => setArchived({ environmentId, input: { id, archived } }),
        archived ? gt("Could not archive agent profile") : gt("Could not restore agent profile"),
      ),
    delete: async (id: AgentProfile["id"], name: string) => {
      if (!(await confirmDelete(name))) return;
      await run(
        () => remove({ environmentId, input: { id } }),
        gt("Could not delete agent profile"),
      );
    },
  };
}

function AgentProfileRow({
  environmentId,
  profile,
  canManage,
  onEdit,
}: {
  readonly environmentId: EnvironmentId;
  readonly profile: AgentProfile;
  readonly canManage: boolean;
  readonly onEdit: () => void;
}) {
  const gt = useGT();
  const actions = useProfileActions(environmentId);
  const isArchived = profile.archivedAt !== null;
  const model = profile.modelSelection?.model;
  return (
    <SettingsRow
      title={
        <span className="flex min-w-0 items-center gap-2">
          {profile.icon ? <span aria-hidden>{profile.icon}</span> : null}
          <span className="truncate">{profile.name}</span>
          {isArchived ? (
            <Badge variant="outline">
              <T>Archived</T>
            </Badge>
          ) : null}
        </span>
      }
      description={
        profile.description ? <span className="line-clamp-2">{profile.description}</span> : null
      }
      status={
        model || !profile.instructionsVisible ? (
          <div className="flex flex-wrap items-center gap-2">
            {model ? <span>{model}</span> : null}
            {!profile.instructionsVisible ? (
              <span>
                <T>Instructions hidden</T>
              </span>
            ) : null}
          </div>
        ) : undefined
      }
      control={
        <Menu>
          <MenuTrigger
            render={
              <Button
                size="icon-sm"
                variant="ghost"
                disabled={actions.busy || !canManage}
                aria-label={gt("Actions for {name}", { name: profile.name })}
              />
            }
          >
            <MoreHorizontalIcon className="size-4" />
          </MenuTrigger>
          <MenuPopup align="end">
            <MenuItem disabled={!profile.instructionsVisible} onClick={onEdit}>
              <PencilIcon />
              <T>Edit</T>
            </MenuItem>
            <MenuItem onClick={() => void actions.archive(profile.id, !isArchived)}>
              {isArchived ? <ArchiveRestoreIcon /> : <ArchiveIcon />}
              {isArchived ? <T>Restore</T> : <T>Archive</T>}
            </MenuItem>
            {isArchived ? (
              <MenuItem onClick={() => void actions.delete(profile.id, profile.name)}>
                <Trash2Icon />
                <T>Delete</T>
              </MenuItem>
            ) : null}
          </MenuPopup>
        </Menu>
      }
    />
  );
}

function AgentProfileIssueRow({
  environmentId,
  issue,
  canManage,
}: {
  readonly environmentId: EnvironmentId;
  readonly issue: AgentProfileIssue;
  readonly canManage: boolean;
}) {
  const messages = useMessages();
  const actions = useProfileActions(environmentId);
  return (
    <SettingsRow
      title={issue.id}
      description={
        <span className="text-destructive">{messages(ISSUE_REASON_LABELS[issue.reason])}</span>
      }
      control={
        <Button
          size="sm"
          variant="outline"
          disabled={actions.busy || !canManage}
          onClick={() => void actions.delete(issue.id, issue.id)}
        >
          <Trash2Icon />
          <T>Delete</T>
        </Button>
      }
    />
  );
}

function AgentProfileEditorDialog({
  environmentId,
  profile,
  onClose,
}: {
  readonly environmentId: EnvironmentId;
  readonly profile: AgentProfile | null;
  readonly onClose: () => void;
}) {
  const [saving, setSaving] = useState(false);
  return (
    <Dialog
      open
      // A stray click outside would discard the unsaved draft; Escape and Cancel still close it.
      disablePointerDismissal
      onOpenChange={(open) => {
        if (!open && !saving) onClose();
      }}
    >
      <DialogPopup className="max-w-xl">
        <AgentProfileEditorForm
          environmentId={environmentId}
          profile={profile}
          saving={saving}
          onSavingChange={setSaving}
          onClose={onClose}
        />
      </DialogPopup>
    </Dialog>
  );
}

function AgentProfileEditorForm({
  environmentId,
  profile,
  saving,
  onSavingChange: setSaving,
  onClose,
}: {
  readonly environmentId: EnvironmentId;
  readonly profile: AgentProfile | null;
  readonly saving: boolean;
  readonly onSavingChange: (saving: boolean) => void;
  readonly onClose: () => void;
}) {
  const gt = useGT();
  const messages = useMessages();
  const [draft, setDraft] = useState<AgentProfileDraft>(() =>
    profile ? profileToDraft(profile) : EMPTY_AGENT_PROFILE_DRAFT,
  );
  const [error, setError] = useState<string | null>(null);
  const canManage = useAtomValue(
    serverEnvironment.createAgentProfile.permissionAtom(environmentId),
  );
  const create = useAtomCommand(serverEnvironment.createAgentProfile, {
    label: "agent profile create",
    reportFailure: false,
  });
  const update = useAtomCommand(serverEnvironment.updateAgentProfile, {
    label: "agent profile update",
    reportFailure: false,
  });
  const patch = (changes: Partial<AgentProfileDraft>) =>
    setDraft((current) => ({ ...current, ...changes }));
  const problem = agentProfileDraftProblem(draft);
  const overLimit = draft.instructions.length > AGENT_PROFILE_INSTRUCTIONS_MAX_LENGTH;

  const submit = async () => {
    if (saving || problem !== null || !canManage) return;
    setSaving(true);
    setError(null);
    const fields = draftToFields(draft);
    const result = draft.editing
      ? await update({
          environmentId,
          input: {
            ...fields,
            id: draft.editing.id,
            expectedRevision: draft.editing.revision,
          },
        })
      : await create({ environmentId, input: fields });
    setSaving(false);
    if (result._tag === "Failure") {
      if (!isAtomCommandInterrupted(result)) {
        setError(failureMessage(squashAtomCommandFailure(result)));
      }
      return;
    }
    onClose();
  };

  return (
    <>
      <DialogHeader>
        <DialogTitle>{draft.editing ? gt("Edit profile") : gt("New profile")}</DialogTitle>
        <DialogDescription>
          <T>Instructions and defaults to start a thread with.</T>
        </DialogDescription>
      </DialogHeader>
      <DialogPanel>
        <fieldset disabled={saving} className="min-w-0 space-y-5">
          {error ? (
            <p className="text-sm text-destructive" role="alert">
              {error}
            </p>
          ) : null}
          <div className="grid gap-3 sm:grid-cols-[6rem_1fr]">
            <Field label={gt("Icon")} htmlFor="agent-profile-icon">
              <Input
                id="agent-profile-icon"
                maxLength={AGENT_PROFILE_ICON_MAX_LENGTH}
                placeholder="🤖"
                value={draft.icon}
                onChange={(event) => patch({ icon: event.target.value })}
              />
            </Field>
            <Field label={gt("Name")} htmlFor="agent-profile-name">
              <Input
                id="agent-profile-name"
                maxLength={AGENT_PROFILE_NAME_MAX_LENGTH}
                placeholder={gt("e.g. Reviewer")}
                value={draft.name}
                onChange={(event) => patch({ name: event.target.value })}
              />
            </Field>
          </div>
          <Field label={gt("Description")} htmlFor="agent-profile-description">
            <Input
              id="agent-profile-description"
              maxLength={AGENT_PROFILE_DESCRIPTION_MAX_LENGTH}
              value={draft.description}
              onChange={(event) => patch({ description: event.target.value })}
            />
          </Field>
          <Field
            label={gt("Instructions")}
            htmlFor="agent-profile-instructions"
            hint={`${draft.instructions.length} / ${AGENT_PROFILE_INSTRUCTIONS_MAX_LENGTH}`}
          >
            <Textarea
              id="agent-profile-instructions"
              className="max-h-64 overflow-y-auto"
              aria-invalid={overLimit}
              placeholder={gt("How should the agent behave?")}
              value={draft.instructions}
              onChange={(event) => patch({ instructions: event.target.value })}
            />
          </Field>
          <div className="grid gap-3 sm:grid-cols-2">
            <Field label={gt("Runtime mode")} htmlFor="agent-profile-runtime-mode">
              <Select
                value={draft.runtimeMode === "" ? INHERIT : draft.runtimeMode}
                onValueChange={(value) =>
                  patch({
                    runtimeMode:
                      runtimeModeOptions.find((mode) => mode === value) ?? ("" as RuntimeMode | ""),
                  })
                }
              >
                <SelectTrigger size="sm" id="agent-profile-runtime-mode">
                  <SelectValue>
                    {draft.runtimeMode === ""
                      ? gt("Use the composer's choice")
                      : messages(runtimeModeConfig[draft.runtimeMode].label)}
                  </SelectValue>
                </SelectTrigger>
                <SelectPopup>
                  <SelectItem value={INHERIT}>
                    <T>Use the composer's choice</T>
                  </SelectItem>
                  {runtimeModeOptions.map((mode) => (
                    <SelectItem key={mode} value={mode}>
                      {messages(runtimeModeConfig[mode].label)}
                    </SelectItem>
                  ))}
                </SelectPopup>
              </Select>
            </Field>
            <Field label={gt("Interaction mode")} htmlFor="agent-profile-interaction-mode">
              <Select
                value={draft.interactionMode === "" ? INHERIT : draft.interactionMode}
                onValueChange={(value) =>
                  patch({
                    interactionMode: value === "default" || value === "plan" ? value : "",
                  })
                }
              >
                <SelectTrigger size="sm" id="agent-profile-interaction-mode">
                  <SelectValue>
                    {draft.interactionMode === ""
                      ? gt("Use the composer's choice")
                      : messages(INTERACTION_MODE_LABELS[draft.interactionMode])}
                  </SelectValue>
                </SelectTrigger>
                <SelectPopup>
                  <SelectItem value={INHERIT}>
                    <T>Use the composer's choice</T>
                  </SelectItem>
                  {(["default", "plan"] as const).map((mode) => (
                    <SelectItem key={mode} value={mode}>
                      {messages(INTERACTION_MODE_LABELS[mode])}
                    </SelectItem>
                  ))}
                </SelectPopup>
              </Select>
            </Field>
          </div>
        </fieldset>
      </DialogPanel>
      <DialogFooter>
        <DialogClose render={<Button variant="outline" size="sm" disabled={saving} />}>
          <T>Cancel</T>
        </DialogClose>
        <Button
          size="sm"
          disabled={saving || problem !== null || !canManage}
          onClick={() => void submit()}
        >
          {draft.editing ? gt("Save profile") : gt("Create profile")}
        </Button>
      </DialogFooter>
    </>
  );
}
