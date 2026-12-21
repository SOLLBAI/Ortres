import type { EnvironmentId, ProjectId } from "@ortres/contracts";
import { T, useGT, Var } from "gt-react";
import { FolderOpenIcon, FolderPlusIcon } from "lucide-react";
import { useState } from "react";

import { reportProjectFailure } from "../../hooks/useProjectGroupUpdate";
import { usePickNativeFolder } from "../../hooks/useOpenProjectFolder";
import { projectEnvironment } from "../../state/projects";
import { useOrchestrationCommand } from "../../state/use-orchestration-command";
import { Button } from "../ui/button";

export interface MissingFolderProject {
  readonly environmentId: EnvironmentId;
  readonly projectId: ProjectId;
  readonly workspaceRoot: string;
}

/** Under a run that failed because the project folder is gone: point the project elsewhere or recreate it. */
export function MissingFolderActions(props: { readonly project: MissingFolderProject }) {
  const { project } = props;
  const gt = useGT();
  const pickNativeFolder = usePickNativeFolder();
  const updateProject = useOrchestrationCommand(projectEnvironment.update, {
    reportFailure: false,
  });
  const [busy, setBusy] = useState(false);
  const [fixedAt, setFixedAt] = useState<string | null>(null);
  const canPick = typeof window !== "undefined" && window.desktopBridge !== undefined;

  const save = async (workspaceRoot: string, createIfMissing: boolean) => {
    setBusy(true);
    const result = await updateProject({
      environmentId: project.environmentId,
      input: {
        projectId: project.projectId,
        workspaceRoot,
        ...(createIfMissing ? { createWorkspaceRootIfMissing: true } : {}),
      },
    });
    setBusy(false);
    if (result._tag === "Failure") {
      reportProjectFailure(gt("Could not restore the project folder"), result);
      return;
    }
    setFixedAt(workspaceRoot);
  };

  const choose = async () => {
    const picked = await pickNativeFolder({
      environmentId: project.environmentId,
      initialPath: project.workspaceRoot,
    });
    if (picked.kind === "picked") await save(picked.path, false);
  };

  if (fixedAt !== null) {
    return (
      <p className="ms-7 pb-1 text-sm text-muted-foreground">
        <T>
          The project now uses <Var>{fixedAt}</Var>. Send your message again.
        </T>
      </p>
    );
  }
  return (
    <div className="ms-7 flex flex-wrap gap-2 pb-1">
      {canPick ? (
        <Button type="button" size="xs" variant="outline" disabled={busy} onClick={choose}>
          <FolderOpenIcon aria-hidden />
          <T>Choose folder…</T>
        </Button>
      ) : null}
      <Button
        type="button"
        size="xs"
        variant="outline"
        disabled={busy}
        onClick={() => save(project.workspaceRoot, true)}
      >
        <FolderPlusIcon aria-hidden />
        <T>Create empty folder</T>
      </Button>
    </div>
  );
}
