import { countRegistryAtoms, listWarmAtoms } from "@t3tools/client-runtime/state/atom-retention";
import { T, useGT } from "gt-react";
import { useState } from "react";

import { appAtomRegistry, evictIdleAppAtoms } from "../../rpc/atomRegistry";
import { Button } from "../ui/button";
import { RefreshIcon } from "../ui/refresh-icon";
import { formatDiagnosticsDuration } from "./DiagnosticsSettings.logic";
import { SettingsSection } from "./settingsLayout";
import { groupWarmAtoms, type WarmAtomGroup } from "./WarmDataDiagnostics.logic";

interface WarmDataSnapshot {
  readonly atomCount: number;
  readonly warmCount: number;
  readonly groups: ReadonlyArray<WarmAtomGroup>;
}

function readWarmData(): WarmDataSnapshot {
  const entries = listWarmAtoms(appAtomRegistry);
  return {
    atomCount: countRegistryAtoms(appAtomRegistry),
    warmCount: entries.length,
    groups: groupWarmAtoms(entries, Date.now()),
  };
}

/** Data kept after its page closed, by kind, so a leak or an oversized cache shows up. */
export function WarmDataDiagnostics() {
  const gt = useGT();
  const [snapshot, setSnapshot] = useState(readWarmData);
  const refresh = () => setSnapshot(readWarmData());
  const dropWarmData = () => {
    evictIdleAppAtoms();
    refresh();
  };

  return (
    <SettingsSection
      title={gt("Warm Data")}
      headerAction={
        <div className="flex items-center gap-1.5">
          <Button size="xs" variant="outline" onClick={dropWarmData}>
            <T>Drop warm data</T>
          </Button>
          <Button
            size="icon-xs"
            variant="ghost-muted"
            onClick={refresh}
            aria-label={gt("Refresh warm data")}
          >
            <RefreshIcon refreshing={false} />
          </Button>
        </div>
      }
    >
      <p className="px-4 py-3 text-xs text-muted-foreground sm:px-5">
        <T>
          Data kept after its page closed, so going back shows it without a server read. Each entry
          is dropped when its idle time ends.
        </T>{" "}
        <span className="font-mono tabular-nums">
          {gt("{warm} warm of {total} held", {
            warm: snapshot.warmCount,
            total: snapshot.atomCount,
          })}
        </span>
      </p>
      <table className="w-full table-fixed border-t border-border/60 text-left text-xs">
        <colgroup>
          <col className="w-[55%]" />
          <col className="w-[15%]" />
          <col className="w-[15%]" />
          <col className="w-[15%]" />
        </colgroup>
        <thead className="border-b border-border/60 text-2xs uppercase tracking-widest text-muted-foreground/70">
          <tr>
            <th className="px-4 py-2 font-semibold sm:pl-5">
              <T>Kind</T>
            </th>
            <th className="px-3 py-2 text-right font-semibold">
              <T>Count</T>
            </th>
            <th className="px-3 py-2 text-right font-semibold">
              <T>Idle</T>
            </th>
            <th className="px-3 py-2 text-right font-semibold sm:pr-5">
              <T>Expires In</T>
            </th>
          </tr>
        </thead>
        <tbody className="divide-y divide-border/50">
          {snapshot.groups.length === 0 ? (
            <tr>
              <td colSpan={4} className="px-4 py-4 text-muted-foreground sm:px-5">
                <T>No warm data is held.</T>
              </td>
            </tr>
          ) : null}
          {snapshot.groups.map((group) => (
            <tr key={group.kind} className="hover:bg-muted/20">
              <td className="truncate px-4 py-2 font-mono sm:pl-5">{group.kind}</td>
              <td className="px-3 py-2 text-right font-mono tabular-nums">{group.count}</td>
              <td className="px-3 py-2 text-right font-mono tabular-nums">
                {formatDiagnosticsDuration(group.oldestIdleMs)}
              </td>
              <td className="px-3 py-2 text-right font-mono tabular-nums sm:pr-5">
                {formatDiagnosticsDuration(group.nextExpiryMs)}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </SettingsSection>
  );
}
