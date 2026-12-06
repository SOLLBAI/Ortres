import { Outlet } from "@tanstack/react-router";

import { ThreadRouteView } from "./ThreadRouteView";
import { GlobalVoiceInputIndicator } from "./chat/GlobalVoiceInputIndicator";
import { M3PluginSlotHost } from "./M3PluginSlotHost";
import { ThreadLinkPrompt } from "./promptLinks/ThreadLinkPrompt";
import { useShownThreadRouteTarget } from "../hooks/useShownThreadRouteTarget";

/**
 * The chat shell: the thread, or the page beneath a full-screen app modal.
 *
 * Render the thread and the modal route here so draft promotion keeps the same ChatView mounted.
 * The Outlet keeps one slot: a modal nested under its own page (`/agents/new`) renders that page
 * through it, so a separate full-height background sibling would squeeze the page and remount it.
 */
export function ChatRouteLayout() {
  const { shownTarget, modalOpen } = useShownThreadRouteTarget();
  return (
    <>
      {shownTarget?.kind === "server" && !modalOpen ? (
        <ThreadLinkPrompt threadRef={shownTarget.threadRef} />
      ) : null}
      {shownTarget ? <ThreadRouteView target={shownTarget} background={modalOpen} /> : null}
      {shownTarget && !modalOpen ? null : <Outlet />}
      <GlobalVoiceInputIndicator hidden={modalOpen} />
      <M3PluginSlotHost />
    </>
  );
}
