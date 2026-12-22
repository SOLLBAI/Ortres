import { T, useGT } from "gt-react";
import { useState } from "react";

import ChatMarkdown from "../ChatMarkdown";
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
import { Textarea } from "../ui/textarea";
import { TEAM_RULE_FILE_MAX_LENGTH } from "./teamUserRules";
import type { TeamRuleFile } from "./types";
import { SegmentedTabs } from "./WorkspaceChrome";

/** Reads or edits one rule file; the caller keys it by file so each opens on its own text. */
export function RuleFileDialog({
  file,
  readOnly,
  onClose,
  onSave,
}: {
  file: TeamRuleFile;
  readOnly: boolean;
  onClose: () => void;
  onSave: (content: string) => void;
}) {
  const gt = useGT();
  const [content, setContent] = useState(file.content);
  const [tab, setTab] = useState<"edit" | "preview">(readOnly ? "preview" : "edit");
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogPopup className="max-w-2xl">
        <DialogHeader>
          <DialogTitle>{file.name}</DialogTitle>
          <DialogDescription>
            {file.sending === "always"
              ? gt("Sent in full to every member of the team.")
              : gt("Members see its name and first line, and open it when they need it.")}
          </DialogDescription>
        </DialogHeader>
        <DialogPanel>
          {readOnly ? null : (
            <SegmentedTabs
              fit
              value={tab}
              onChange={setTab}
              tabs={[
                { id: "edit", label: gt("Edit") },
                { id: "preview", label: gt("Preview") },
              ]}
            />
          )}
          {tab === "edit" ? (
            <Textarea
              aria-label={gt("Content of {name}", { name: file.name })}
              value={content}
              maxLength={TEAM_RULE_FILE_MAX_LENGTH}
              rows={12}
              onChange={(event) => setContent(event.currentTarget.value)}
            />
          ) : (
            <div className="min-h-64 text-sm">
              <ChatMarkdown text={content} cwd={undefined} isStreaming={false} />
            </div>
          )}
        </DialogPanel>
        <DialogFooter>
          <Button size="sm" variant="outline" onClick={onClose}>
            {readOnly ? <T>Close</T> : <T>Cancel</T>}
          </Button>
          {readOnly ? null : (
            <Button
              size="sm"
              disabled={content.trim() === "" || content === file.content}
              onClick={() => onSave(content)}
            >
              <T>Save</T>
            </Button>
          )}
        </DialogFooter>
      </DialogPopup>
    </Dialog>
  );
}
