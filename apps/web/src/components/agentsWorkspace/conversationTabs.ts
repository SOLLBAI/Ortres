export type ConversationTab = "chat" | "workflow" | "tasks";

export interface ConversationTabItem {
  readonly id: ConversationTab;
  readonly label: string;
  readonly badge?: number;
}

/**
 * The conversation header's tabs. There is no Activity tab: workspace events still show in
 * Team Overview's per-member Recent activity section.
 */
export function conversationTabs(
  gt: (text: string) => string,
  input: { readonly isGroup: boolean; readonly taskCount: number },
): ReadonlyArray<ConversationTabItem> {
  return [
    { id: "chat", label: input.isGroup ? gt("Team Chat") : gt("Chat") },
    { id: "workflow", label: gt("Workflow") },
    { id: "tasks", label: gt("Tasks"), badge: input.taskCount },
  ];
}
