import { T, useGT } from "gt-react";
import { SquareIcon } from "lucide-react";
import { useState } from "react";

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
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";

/**
 * The team chat's Stop, in place of Send while the team works. It stops every running session,
 * so it asks first; Stop on one member's row does not.
 */
export function StopAllButton({
  count,
  disabled,
  onConfirm,
  only,
}: {
  count: number;
  disabled: boolean;
  onConfirm: () => void;
  /** Stops just this member (the one plain messages go to); the others keep working. */
  only?: { readonly name: string; readonly onConfirm: () => void } | undefined;
}) {
  const gt = useGT();
  const [confirming, setConfirming] = useState(false);
  return (
    <>
      <Tooltip>
        <TooltipTrigger
          render={
            <Button
              aria-label={gt(
                "{count, plural, one {Stop the running session} other {Stop all {count} running sessions}}",
                { count },
              )}
              size="icon-sm"
              variant="destructive"
              disabled={disabled}
              onClick={() => setConfirming(true)}
            />
          }
        >
          <SquareIcon className="size-3.5 fill-current" />
        </TooltipTrigger>
        <TooltipPopup side="top">
          <T>Stop all</T>
        </TooltipPopup>
      </Tooltip>
      <AlertDialog open={confirming} onOpenChange={setConfirming}>
        <AlertDialogPopup>
          <AlertDialogHeader>
            <AlertDialogTitle>
              {gt(
                "{count, plural, one {Stop the running session?} other {Stop all {count} running sessions?}}",
                { count },
              )}
            </AlertDialogTitle>
            <AlertDialogDescription>
              <T>
                Every member that is working now stops, the manager too. What they already wrote
                stays in the chat.
              </T>
              {only === undefined ? null : (
                <>
                  {" "}
                  {gt(
                    "To stop only @{name}, pick it below: the members it already handed work to keep working.",
                    { name: only.name },
                  )}
                </>
              )}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogClose render={<Button variant="outline" />}>
              <T>Keep working</T>
            </AlertDialogClose>
            {only === undefined ? null : (
              <Button
                variant="outline"
                onClick={() => {
                  setConfirming(false);
                  only.onConfirm();
                }}
              >
                {gt("Stop only @{name}", { name: only.name })}
              </Button>
            )}
            <Button
              variant="destructive"
              onClick={() => {
                setConfirming(false);
                onConfirm();
              }}
            >
              <T>Stop all</T>
            </Button>
          </AlertDialogFooter>
        </AlertDialogPopup>
      </AlertDialog>
    </>
  );
}
