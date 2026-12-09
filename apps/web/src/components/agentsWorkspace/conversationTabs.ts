export type ConversationMiddleTab = "chat" | "workflow" | "tasks";

export interface ConversationTab {
  readonly id: ConversationMiddleTab;
  readonly label: string;
  readonly badge?: number;
}

/**
 * The tabs above a conversation: chat, workflow and tasks. There is deliberately no Activity tab;
 * workspace events still show in Team Overview's Recent activity.
 */
export function conversationHeaderTabs(input: {
  readonly labels: { readonly chat: string; readonly workflow: string; readonly tasks: string };
  readonly taskBadge: number;
}): ReadonlyArray<ConversationTab> {
  return [
    { id: "chat", label: input.labels.chat },
    { id: "workflow", label: input.labels.workflow },
    { id: "tasks", label: input.labels.tasks, badge: input.taskBadge },
  ];
}
