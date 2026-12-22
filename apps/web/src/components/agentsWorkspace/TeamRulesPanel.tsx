import { T, useGT } from "gt-react";
import {
  FileTextIcon,
  MoreHorizontalIcon,
  PencilIcon,
  PlusIcon,
  Trash2Icon,
  UploadIcon,
} from "lucide-react";
import { useRef, useState } from "react";

import { cn } from "~/lib/utils";
import { Button } from "../ui/button";
import { Input } from "../ui/input";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "../ui/menu";
import { Switch } from "../ui/switch";
import { toastManager } from "../ui/toast";
import { RuleFileDialog } from "./RuleFileDialog";
import { PanelSection } from "./TeamPanelSection";
import {
  ALWAYS_SENT_MAX_LENGTH,
  newRuleFile,
  ruleFileProblem,
  TEAM_RULE_FILE_LIMIT,
  TEAM_RULE_FILE_MAX_LENGTH,
  TEAM_RULE_LIMIT,
  TEAM_RULE_MAX_LENGTH,
  withRule,
  cleanRuleText,
  type RuleFileProblem,
} from "./teamUserRules";
import type { TeamRule, TeamRuleFile, WorkspaceGroup } from "./types";
import { newId } from "./workspaceData";

/** Changes the team from its latest copy, so an Undo keeps what changed since. */
export type UpdateTeamRules = (update: (group: WorkspaceGroup) => Partial<WorkspaceGroup>) => void;

type Gt = ReturnType<typeof useGT>;

function fileProblemMessage(problem: RuleFileProblem, name: string, gt: Gt): string {
  switch (problem) {
    case "not-markdown":
      return gt("{name} is not a Markdown file.", { name });
    case "empty":
      return gt("{name} is empty.", { name });
    case "too-long":
      return gt("{name} is too long. A rule file can have {count} characters.", {
        name,
        count: TEAM_RULE_FILE_MAX_LENGTH,
      });
    case "too-many":
      return gt("A team can have {count} rule files.", { count: TEAM_RULE_FILE_LIMIT });
    case "name-taken":
      return gt("The team already has a file named {name}.", { name });
  }
}

const insertedAt = <Item extends { readonly id: string }>(
  items: ReadonlyArray<Item>,
  item: Item,
  index: number,
): ReadonlyArray<Item> =>
  items.some((existing) => existing.id === item.id)
    ? items
    : [...items.slice(0, index), item, ...items.slice(index)];

function offerUndo(title: string, undo: () => void, gt: Gt) {
  toastManager.add({
    type: "success",
    title,
    actionProps: { children: gt("Undo"), onClick: undo },
  });
}

/** One line to type a rule in; Enter saves and Escape leaves it as it was. */
function RuleInput({
  initial,
  others,
  onSave,
  onClose,
}: {
  initial: string;
  others: ReadonlyArray<TeamRule>;
  onSave: (text: string) => void;
  onClose: () => void;
}) {
  const gt = useGT();
  const [text, setText] = useState(initial);
  const cleaned = cleanRuleText(text);
  const duplicate = others.some((rule) => rule.text.toLowerCase() === cleaned.toLowerCase());
  const save = () => {
    if (cleaned === "" || duplicate) return;
    onSave(cleaned);
    setText("");
  };
  return (
    <div className="min-w-0 flex-1 space-y-2 py-1">
      <Input
        autoFocus
        aria-label={gt("Rule")}
        placeholder={gt("Run the tests before saying done")}
        value={text}
        maxLength={TEAM_RULE_MAX_LENGTH}
        aria-invalid={duplicate}
        onValueChange={setText}
        onKeyDown={(event) => {
          if (event.nativeEvent.isComposing) return;
          if (event.key === "Enter") {
            event.preventDefault();
            save();
          } else if (event.key === "Escape") {
            event.stopPropagation();
            onClose();
          }
        }}
      />
      {duplicate ? (
        <p role="alert" className="text-3xs text-destructive">
          <T>The team already has this rule.</T>
        </p>
      ) : null}
      <div className="flex justify-end gap-2">
        <Button size="xs" variant="ghost-muted" onClick={onClose}>
          <T>Cancel</T>
        </Button>
        <Button size="xs" disabled={cleaned === "" || duplicate} onClick={save}>
          <T>Save</T>
        </Button>
      </div>
    </div>
  );
}

function RuleList({
  rules,
  readOnly,
  editing,
  onEditingChange,
  onUpdate,
}: {
  rules: ReadonlyArray<TeamRule>;
  readOnly: boolean;
  editing: string | null;
  onEditingChange: (ruleId: string | null) => void;
  onUpdate: UpdateTeamRules;
}) {
  const gt = useGT();
  const [adding, setAdding] = useState(false);
  const full = rules.length >= TEAM_RULE_LIMIT;
  const remove = (rule: TeamRule, index: number) => {
    onUpdate((group) => ({
      rules: (group.rules ?? []).filter((existing) => existing.id !== rule.id),
    }));
    offerUndo(
      gt("Rule removed"),
      () => onUpdate((group) => ({ rules: insertedAt(group.rules ?? [], rule, index) })),
      gt,
    );
  };
  return (
    <PanelSection
      title={<T>Rules</T>}
      action={
        <span className="text-3xs text-muted-foreground">
          {gt("{count} of {limit}", { count: rules.length, limit: TEAM_RULE_LIMIT })}
        </span>
      }
    >
      {rules.length === 0 && !adding ? (
        <p className="pb-2 text-xs text-muted-foreground">
          <T>Give the team its first rule. Every member follows it.</T>
        </p>
      ) : null}
      <ol>
        {rules.map((rule, index) => (
          <li key={rule.id} className="group flex min-h-11 items-start gap-2 py-1.5">
            <span className="w-5 shrink-0 pt-1 text-xs text-muted-foreground tabular-nums">
              {index + 1}
            </span>
            {editing === rule.id ? (
              <RuleInput
                initial={rule.text}
                others={rules.filter((other) => other.id !== rule.id)}
                onSave={(text) => {
                  onUpdate((group) => ({
                    rules: (group.rules ?? []).map((existing) =>
                      existing.id === rule.id ? { ...existing, text } : existing,
                    ),
                  }));
                  onEditingChange(null);
                }}
                onClose={() => onEditingChange(null)}
              />
            ) : (
              <>
                <div className="min-w-0 flex-1 pt-1">
                  <p className="text-xs leading-relaxed wrap-anywhere">{rule.text}</p>
                  {rule.addedBy === undefined ? null : (
                    <p className="text-3xs text-muted-foreground">
                      <T>Added from chat</T>
                    </p>
                  )}
                </div>
                {readOnly ? null : (
                  <span className="flex shrink-0 opacity-0 transition-opacity group-focus-within:opacity-100 group-hover:opacity-100 pointer-coarse:opacity-100">
                    <Button
                      aria-label={gt("Edit rule {number}", { number: index + 1 })}
                      size="icon-sm"
                      variant="ghost"
                      onClick={() => onEditingChange(rule.id)}
                    >
                      <PencilIcon className="size-3.5" />
                    </Button>
                    <Button
                      aria-label={gt("Remove rule {number}", { number: index + 1 })}
                      size="icon-sm"
                      variant="ghost"
                      onClick={() => remove(rule, index)}
                    >
                      <Trash2Icon className="size-3.5" />
                    </Button>
                  </span>
                )}
              </>
            )}
          </li>
        ))}
      </ol>
      {readOnly ? null : adding && !full ? (
        <RuleInput
          initial=""
          others={rules}
          onSave={(text) =>
            onUpdate((group) => {
              const next = withRule(group.rules ?? [], { id: newId(), text });
              return next === null ? {} : { rules: next };
            })
          }
          onClose={() => setAdding(false)}
        />
      ) : (
        <Button
          className="mt-2"
          size="xs"
          variant="outline"
          disabled={full}
          onClick={() => setAdding(true)}
        >
          <PlusIcon className="size-3.5" />
          <T>Add a rule</T>
        </Button>
      )}
    </PanelSection>
  );
}

function RuleFiles({
  files,
  readOnly,
  onUpdate,
}: {
  files: ReadonlyArray<TeamRuleFile>;
  readOnly: boolean;
  onUpdate: UpdateTeamRules;
}) {
  const gt = useGT();
  const inputRef = useRef<HTMLInputElement>(null);
  /** The file a pick replaces; null adds new ones. */
  const replacing = useRef<string | null>(null);
  const [openId, setOpenId] = useState<string | null>(null);
  const [dragging, setDragging] = useState(false);
  const open = files.find((file) => file.id === openId) ?? null;

  const changeFile = (id: string, patch: Partial<TeamRuleFile>) =>
    onUpdate((group) => ({
      ruleFiles: (group.ruleFiles ?? []).map((file) =>
        file.id === id ? { ...file, ...patch } : file,
      ),
    }));

  const take = async (picked: ReadonlyArray<File>, replaceId: string | null) => {
    const current = files.filter((file) => file.id !== replaceId);
    for (const file of replaceId === null ? picked : picked.slice(0, 1)) {
      // A UTF-8 character takes at most 4 bytes, so a larger file is too long without reading it.
      const content = file.size > TEAM_RULE_FILE_MAX_LENGTH * 4 ? null : await file.text();
      const problem =
        content === null ? "too-long" : ruleFileProblem({ name: file.name, content }, current);
      if (content === null || problem !== null) {
        toastManager.add({
          type: "error",
          title: fileProblemMessage(problem ?? "too-long", file.name, gt),
        });
        continue;
      }
      const added = newRuleFile({ id: replaceId ?? newId(), name: file.name, content });
      current.push(added);
      if (replaceId === null) {
        onUpdate((group) => ({ ruleFiles: [...(group.ruleFiles ?? []), added] }));
      } else {
        changeFile(replaceId, added);
      }
    }
  };

  const pick = (replaceId: string | null) => {
    replacing.current = replaceId;
    inputRef.current?.click();
  };

  const remove = (file: TeamRuleFile, index: number) => {
    onUpdate((group) => ({
      ruleFiles: (group.ruleFiles ?? []).filter((existing) => existing.id !== file.id),
    }));
    offerUndo(
      gt("{name} removed", { name: file.name }),
      () => onUpdate((group) => ({ ruleFiles: insertedAt(group.ruleFiles ?? [], file, index) })),
      gt,
    );
  };

  return (
    <PanelSection
      title={<T>Files</T>}
      action={
        readOnly ? null : (
          <Button size="xs" variant="outline" onClick={() => pick(null)}>
            <UploadIcon className="size-3.5" />
            <T>Upload .md</T>
          </Button>
        )
      }
    >
      <div
        className={cn("rounded-lg", dragging && "ring-2 ring-inset ring-ring")}
        onDragOver={(event) => {
          if (readOnly || !event.dataTransfer.types.includes("Files")) return;
          event.preventDefault();
          setDragging(true);
        }}
        onDragLeave={() => setDragging(false)}
        onDrop={(event) => {
          if (readOnly) return;
          event.preventDefault();
          setDragging(false);
          void take([...event.dataTransfer.files], null);
        }}
      >
        {files.length === 0 ? (
          <p className="py-2 text-xs text-muted-foreground">
            {readOnly
              ? gt("No rule files.")
              : gt("Drop a Markdown file here for longer guidance, such as a code style.")}
          </p>
        ) : (
          <ul>
            {files.map((file, index) => {
              const tooLong = file.content.length > ALWAYS_SENT_MAX_LENGTH;
              return (
                <li key={file.id} className="flex min-h-13 items-center gap-3">
                  <button
                    type="button"
                    className="flex min-w-0 flex-1 items-center gap-3 rounded-md py-1.5 text-start focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring focus-visible:outline-hidden"
                    onClick={() => setOpenId(file.id)}
                  >
                    <FileTextIcon className="size-4.5 shrink-0 text-muted-foreground" />
                    <span className="min-w-0">
                      <span className="block truncate text-xs">{file.name}</span>
                      <span className="block text-3xs text-muted-foreground">
                        {file.sending === "always" ? gt("Always sent") : gt("Read when needed")}
                      </span>
                    </span>
                  </button>
                  {readOnly ? null : (
                    <Menu>
                      <MenuTrigger
                        aria-label={gt("Actions for {name}", { name: file.name })}
                        render={<Button size="icon-sm" variant="ghost" />}
                      >
                        <MoreHorizontalIcon className="size-4" />
                      </MenuTrigger>
                      <MenuPopup align="end">
                        <MenuItem onClick={() => setOpenId(file.id)}>
                          <T>Open</T>
                        </MenuItem>
                        {file.sending === "always" ? (
                          <MenuItem onClick={() => changeFile(file.id, { sending: "when-needed" })}>
                            <T>Read when needed</T>
                          </MenuItem>
                        ) : (
                          <MenuItem
                            disabled={tooLong}
                            onClick={() => changeFile(file.id, { sending: "always" })}
                          >
                            {tooLong ? gt("Too long to always send") : gt("Always send")}
                          </MenuItem>
                        )}
                        <MenuItem onClick={() => pick(file.id)}>
                          <T>Replace file</T>
                        </MenuItem>
                        <MenuItem variant="destructive" onClick={() => remove(file, index)}>
                          <T>Remove</T>
                        </MenuItem>
                      </MenuPopup>
                    </Menu>
                  )}
                </li>
              );
            })}
          </ul>
        )}
      </div>
      <input
        ref={inputRef}
        type="file"
        accept=".md,.markdown"
        multiple
        hidden
        aria-label={gt("Rule files")}
        onChange={(event) => {
          const picked = [...(event.currentTarget.files ?? [])];
          event.currentTarget.value = "";
          void take(picked, replacing.current);
        }}
      />
      {open === null ? null : (
        <RuleFileDialog
          key={open.id}
          file={open}
          readOnly={readOnly}
          onClose={() => setOpenId(null)}
          onSave={(content) => {
            changeFile(open.id, {
              content,
              ...(content.length > ALWAYS_SENT_MAX_LENGTH ? { sending: "when-needed" } : {}),
            });
            setOpenId(null);
          }}
        />
      )}
    </PanelSection>
  );
}

/** The rules every member of the team follows: short lines, Markdown files, and who may add them. */
export function TeamRulesPanel({
  group,
  editing,
  onEditingChange,
  onUpdate,
}: {
  group: WorkspaceGroup;
  /** The rule open for editing, set by the page so the chat card can open one. */
  editing: string | null;
  onEditingChange: (ruleId: string | null) => void;
  /** Omitted while the team is read-only. */
  onUpdate?: UpdateTeamRules | undefined;
}) {
  const readOnly = onUpdate === undefined;
  const update = onUpdate ?? (() => {});
  return (
    <>
      <RuleList
        rules={group.rules ?? []}
        readOnly={readOnly}
        editing={editing}
        onEditingChange={onEditingChange}
        onUpdate={update}
      />
      <RuleFiles files={group.ruleFiles ?? []} readOnly={readOnly} onUpdate={update} />
      {readOnly ? null : (
        <PanelSection>
          <label className="flex items-center justify-between gap-3">
            <span className="min-w-0">
              <span className="block text-xs">
                <T>Agents add rules from chat</T>
              </span>
              <span className="block text-3xs text-muted-foreground">
                <T>Only when you ask them to remember</T>
              </span>
            </span>
            <Switch
              checked={group.rulesFromChat !== false}
              onCheckedChange={(rulesFromChat) => update(() => ({ rulesFromChat }))}
            />
          </label>
        </PanelSection>
      )}
    </>
  );
}
