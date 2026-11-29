export type HistoryDirection = "back" | "forward";

export function canNavigateHistory(direction: HistoryDirection): boolean {
  const navigation = window.navigation as Navigation | undefined;
  if (navigation === undefined) {
    return direction === "back" ? window.history.length > 1 : false;
  }
  return direction === "back" ? navigation.canGoBack : navigation.canGoForward;
}

export function navigateHistory(direction: HistoryDirection) {
  if (direction === "back") window.history.back();
  else window.history.forward();
}
