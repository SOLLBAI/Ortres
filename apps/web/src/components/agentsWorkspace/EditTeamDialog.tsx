import { T, useGT } from "gt-react";
import { useRef, useState } from "react";

import { Button } from "../ui/button";
import {
  Dialog,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogPanel,
  DialogPopup,
  DialogTitle,
} from "../ui/dialog";
import { Input } from "../ui/input";
import { Textarea } from "../ui/textarea";
import { AvatarPicker } from "./AvatarPicker";
import { TEAM_NAME_MAX_LENGTH, teamNameProblem } from "./teamDraft";
import type { WorkspaceGroup } from "./types";

export interface TeamEditPatch {
  readonly name: string;
  readonly description: string;
  readonly avatar?: string | undefined;
}

/**
 * Edits a team's name, description and logo in one dialog. Everything applies on Save, so Cancel
 * discards a half-edited name. Two teams in one project may not share a name.
 */
export function EditTeamDialog({
  group,
  teams,
  open,
  selectName,
  onClose,
  onSave,
}: {
  group: WorkspaceGroup;
  open: boolean;
  /** Every team in the project, including this one and teams still in the undo window. */
  teams: ReadonlyArray<Pick<WorkspaceGroup, "id" | "name" | "deletedAt">>;
  /** Focuses and selects the name, for the name/pencil entry point. */
  selectName: boolean;
  onClose: () => void;
  onSave: (patch: TeamEditPatch) => void;
}) {
  const gt = useGT();
  const [name, setName] = useState(group.name);
  const [description, setDescription] = useState(group.description ?? "");
  const [avatar, setAvatar] = useState(group.avatar);
  const nameRef = useRef<HTMLInputElement>(null);
  const nameProblem = teamNameProblem(name, teams, group.id);
  const nameError =
    nameProblem === "missing-name"
      ? gt("Give the team a name.")
      : nameProblem === "duplicate-name"
        ? gt("Another team already has this name.")
        : nameProblem === "deleted-name"
          ? gt(
              "A deleted team still waiting for undo uses this name. Undo it, or pick another name.",
            )
          : null;

  const save = () => {
    if (nameProblem !== null) {
      nameRef.current?.focus();
      return;
    }
    onSave({ name: name.trim(), description: description.trim(), avatar });
  };

  return (
    <Dialog
      open={open}
      // Base UI's modal focus guard makes the panel inert after the form updates, so this
      // dialog stays non-modal; its backdrop still blocks the page behind it.
      modal={false}
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
    >
      <DialogPopup className="max-w-md">
        <DialogHeader>
          <DialogTitle>{gt("Edit team")}</DialogTitle>
          <DialogDescription>
            <T>Change the team's name, description and logo.</T>
          </DialogDescription>
        </DialogHeader>
        <DialogPanel>
          <div className="grid gap-1">
            <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
              <T>Team name</T>
            </span>
            <Input
              ref={nameRef}
              size="sm"
              value={name}
              maxLength={TEAM_NAME_MAX_LENGTH}
              aria-label={gt("Team name")}
              aria-invalid={nameProblem !== null}
              aria-describedby={nameError === null ? undefined : "team-name-error"}
              autoFocus={selectName}
              onValueChange={setName}
              onFocus={(event) => {
                if (selectName) event.currentTarget.select();
              }}
              onKeyDown={(event) => {
                if (event.key === "Enter" && !event.nativeEvent.isComposing) {
                  event.preventDefault();
                  save();
                }
              }}
            />
            {nameError === null ? null : (
              <span id="team-name-error" role="alert" className="text-2xs text-destructive">
                {nameError}
              </span>
            )}
          </div>
          <label className="grid gap-1">
            <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
              <T>Description</T>
            </span>
            <Textarea
              value={description}
              placeholder={gt("What is this team for? (optional)")}
              onChange={(event) => setDescription(event.currentTarget.value)}
              rows={2}
            />
          </label>
          <div className="grid gap-1">
            <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
              <T>Team avatar</T>
            </span>
            <AvatarPicker
              name={name || group.name}
              color={group.color}
              value={avatar}
              onChange={setAvatar}
            />
          </div>
        </DialogPanel>
        <DialogFooter>
          <Button type="button" size="sm" variant="outline" onClick={onClose}>
            <T>Cancel</T>
          </Button>
          <Button type="button" size="sm" disabled={nameProblem !== null} onClick={save}>
            <T>Save</T>
          </Button>
        </DialogFooter>
      </DialogPopup>
    </Dialog>
  );
}
