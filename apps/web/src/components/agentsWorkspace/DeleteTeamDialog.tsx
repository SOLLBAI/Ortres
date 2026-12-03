import { T, useGT } from "gt-react";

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

/** Confirms a team deletion. Cancel is the default focus; the delete button is destructive. */
export function DeleteTeamDialog({
  open,
  teamName,
  onOpenChange,
  onConfirm,
}: {
  open: boolean;
  teamName: string;
  onOpenChange: (open: boolean) => void;
  onConfirm: () => void;
}) {
  const gt = useGT();
  return (
    <AlertDialog open={open} onOpenChange={onOpenChange}>
      <AlertDialogPopup>
        <AlertDialogHeader>
          <AlertDialogTitle>{gt("Delete {team}?", { team: teamName })}</AlertDialogTitle>
          <AlertDialogDescription>
            <T>
              This deletes the team with its agents, tasks and todos, messages and workflow links.
              You can undo this for 1 hour. After that the team is deleted permanently.
            </T>
          </AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogClose render={<Button variant="outline" />}>
            <T>Cancel</T>
          </AlertDialogClose>
          <Button variant="destructive" onClick={onConfirm}>
            <T>Delete team</T>
          </Button>
        </AlertDialogFooter>
      </AlertDialogPopup>
    </AlertDialog>
  );
}
