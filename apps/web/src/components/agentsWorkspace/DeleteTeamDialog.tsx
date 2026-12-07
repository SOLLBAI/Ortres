import { T, useGT } from "gt-react";
import { useRef, useState } from "react";

import {
  AlertDialog,
  AlertDialogClose,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogPopup,
  AlertDialogTitle,
} from "../ui/alert-dialog";
import { Button } from "../ui/button";
import { Checkbox } from "../ui/checkbox";

/**
 * Confirms a team deletion. Cancel is the default focus; the delete button is destructive. The
 * members' sessions are kept unless the user ticks the box; either way they go only at the purge.
 */
export function DeleteTeamDialog({
  open,
  teamName,
  onOpenChange,
  onConfirm,
}: {
  open: boolean;
  teamName: string;
  onOpenChange: (open: boolean) => void;
  onConfirm: (deleteSessions: boolean) => void;
}) {
  const gt = useGT();
  const [deleteSessions, setDeleteSessions] = useState(false);
  // Cancel stays the default focus; the checkbox above it would take it otherwise.
  const cancelRef = useRef<HTMLButtonElement>(null);
  return (
    <AlertDialog
      open={open}
      onOpenChange={(next) => {
        if (!next) setDeleteSessions(false);
        onOpenChange(next);
      }}
    >
      <AlertDialogPopup initialFocus={cancelRef}>
        <AlertDialogHeader>
          <AlertDialogTitle>{gt("Delete {team}?", { team: teamName })}</AlertDialogTitle>
          <AlertDialogDescription>
            <T>
              This deletes the team with its agents, tasks and todos, messages and workflow links.
              You can undo this for 1 hour. After that the team is deleted permanently.
            </T>
          </AlertDialogDescription>
        </AlertDialogHeader>
        <label className="flex items-start gap-2 px-6 text-sm">
          <Checkbox
            className="mt-0.5"
            checked={deleteSessions}
            onCheckedChange={(checked) => setDeleteSessions(checked === true)}
          />
          <span>
            <T>
              Also delete the members' sessions (their chats and tool calls). Their git branches are
              kept; clean worktrees are removed when the undo hour ends.
            </T>
          </span>
        </label>
        <AlertDialogFooter>
          <AlertDialogClose ref={cancelRef} render={<Button variant="outline" />}>
            <T>Cancel</T>
          </AlertDialogClose>
          <Button
            variant="destructive"
            onClick={() => {
              onConfirm(deleteSessions);
              setDeleteSessions(false);
            }}
          >
            <T>Delete team</T>
          </Button>
        </AlertDialogFooter>
      </AlertDialogPopup>
    </AlertDialog>
  );
}
