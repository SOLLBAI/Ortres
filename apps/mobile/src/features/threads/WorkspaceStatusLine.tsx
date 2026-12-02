import { msg, useGT, useMessages } from "gt-react-native";
import { Alert, Pressable, View } from "react-native";

import {
  shortWorkspaceCommit,
  type ThreadWorkspaceStatus,
} from "@t3tools/client-runtime/workspace-status";

import { AppText as Text } from "../../components/ui/AppText";
import { SymbolView } from "../../components/ui/AppSymbol";

/** The compact branch/worktree line under an active thread's composer. */
export function WorkspaceStatusLine(props: {
  readonly status: ThreadWorkspaceStatus;
  readonly onPress: () => void;
}) {
  const gt = useGT();
  const m = useMessages();
  const { status } = props;
  if (status.kind === "unknown") return null;

  if (status.kind === "no-repository") {
    return (
      <Pressable
        accessibilityRole="button"
        accessibilityLabel={m(msg("Not a Git repository"))}
        onPress={props.onPress}
        className="max-w-full mt-1.5 flex-row items-center justify-center gap-1 self-center rounded-lg px-2 py-1 active:bg-subtle-strong"
      >
        <SymbolView
          name="folder"
          size={12}
          tintColorClassName="accent-foreground-muted"
          type="monochrome"
        />
        <Text className="text-xs text-foreground-muted" numberOfLines={1}>
          {m(msg("Not a Git repository"))}
        </Text>
      </Pressable>
    );
  }

  const workspaceLabel =
    status.workspace === "worktree" ? m(msg("Current worktree")) : m(msg("Current checkout"));
  const fullLabel =
    status.kind === "branch"
      ? `${status.branch} · ${workspaceLabel}`
      : `${m(msg("Detached HEAD"))}${status.commit === null ? "" : ` @ ${shortWorkspaceCommit(status.commit)}`} · ${workspaceLabel}`;

  return (
    <Pressable
      accessibilityRole="button"
      accessibilityLabel={fullLabel}
      accessibilityHint={gt("Opens branches and worktrees")}
      onPress={props.onPress}
      onLongPress={() => Alert.alert(m(msg("Branch")), fullLabel)}
      className="max-w-full mt-1.5 flex-row items-center justify-center gap-1 self-center rounded-lg px-2 py-1 active:bg-subtle-strong"
    >
      <SymbolView
        name={status.kind === "branch" ? "arrow.triangle.branch" : "git.commit"}
        size={12}
        tintColorClassName="accent-foreground-muted"
        type="monochrome"
      />
      <Text
        className="min-w-0 shrink text-xs text-foreground-muted"
        numberOfLines={1}
        ellipsizeMode="middle"
      >
        {status.kind === "branch"
          ? status.branch
          : `${m(msg("Detached HEAD"))}${status.commit === null ? "" : ` @ ${shortWorkspaceCommit(status.commit)}`}`}
      </Text>
      <View className="flex-row items-center gap-1">
        <Text className="text-xs text-foreground-muted">·</Text>
        <SymbolView
          name={status.workspace === "worktree" ? "square.split.2x1" : "folder"}
          size={12}
          tintColorClassName="accent-foreground-muted"
          type="monochrome"
        />
        <Text className="text-xs text-foreground-muted" numberOfLines={1}>
          {workspaceLabel}
        </Text>
      </View>
    </Pressable>
  );
}
