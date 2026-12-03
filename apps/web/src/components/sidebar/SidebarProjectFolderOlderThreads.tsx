import { ChevronDownIcon } from "lucide-react";
import { useGT } from "gt-react";

import { useFolderOlderSettledPages } from "../../state/olderSettledShelf";
import type { SidebarProjectSnapshot } from "../../sidebarProjectGrouping";
import { sidebarFolderRowId } from "./SidebarProjectFolderHeader";

/**
 * An open folder's last row while its projects have older settled threads this client does not
 * hold; a press loads the next page. It stays mounted without a row: loaded pages unmount with it.
 */
export function SidebarProjectFolderOlderThreads(props: {
  group: SidebarProjectSnapshot;
  collapsed: boolean;
  count: number;
}) {
  const gt = useGT();
  const pages = useFolderOlderSettledPages({
    projects: props.group.memberProjectRefs,
    expanded: !props.collapsed,
  });
  if (props.collapsed || props.count === 0) return null;
  const rowId = sidebarFolderRowId(props.group.projectKey);
  return (
    <li className="list-none">
      <button
        type="button"
        data-sidebar-row={`${rowId}:older`}
        data-sidebar-parent={rowId}
        aria-disabled={pages.loading}
        onClick={() => {
          if (!pages.loading) pages.loadMore();
        }}
        className="flex h-9 w-full cursor-pointer items-center gap-2.5 rounded-md px-2.5 text-left text-sm text-sidebar-muted-foreground hover:bg-sidebar-row-hover hover:text-sidebar-foreground aria-disabled:cursor-default"
      >
        <ChevronDownIcon aria-hidden className="size-4 shrink-0" />
        {pages.loading
          ? gt("Loading")
          : pages.failed
            ? gt("Could not load older threads. Retry")
            : gt("{count, plural, one {{count} older thread} other {{count} older threads}}", {
                count: props.count,
              })}
      </button>
    </li>
  );
}
