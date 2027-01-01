set -eu
STATE_DIR="$HOME/.t3/ssh-launch/@@T3_STATE_KEY@@"
PID_FILE="$STATE_DIR/pid"
PORT_FILE="$STATE_DIR/port"
MANAGED_FILE="$STATE_DIR/managed"
LAUNCHER_ID="@@T3_LAUNCHER_ID@@"
RECORDED_LAUNCHER="$(cat "$STATE_DIR/launcher" 2>/dev/null || true)"
# Another desktop with the same connection details launched this server.
if [ -n "$LAUNCHER_ID" ] && [ -n "$RECORDED_LAUNCHER" ] && [ "$RECORDED_LAUNCHER" != "$LAUNCHER_ID" ]; then
  printf '{"stopped":false}\n'
  exit 0
fi
REMOTE_MANAGED="$(cat "$MANAGED_FILE" 2>/dev/null || true)"
REMOTE_PID="$(cat "$PID_FILE" 2>/dev/null || true)"
managed_server_running() {
  [ -n "$1" ] && kill -0 "$1" 2>/dev/null || return 1
  if MANAGED_ARGS="$(ps -ww -o args= -p "$1" 2>/dev/null)"; then
    case "$MANAGED_ARGS" in
      *" serve --host 127.0.0.1 --port "[0-9]*) return 0 ;;
    esac
    return 1
  fi
  ! ps -ww -o args= -p "$$" >/dev/null 2>&1
}
if [ "$REMOTE_MANAGED" != "external" ] && managed_server_running "$REMOTE_PID"; then
  kill "$REMOTE_PID" 2>/dev/null || true
  WAIT_COUNT=0
  while kill -0 "$REMOTE_PID" 2>/dev/null && [ "$WAIT_COUNT" -lt 20 ]; do
    WAIT_COUNT=$((WAIT_COUNT + 1))
    sleep 0.1
  done
  if kill -0 "$REMOTE_PID" 2>/dev/null; then
    printf 'Remote Ortres server with PID %s did not stop within 2 seconds. Its ownership files were kept.\n' "$REMOTE_PID" >&2
    exit 1
  fi
fi
rm -f "$PID_FILE" "$PORT_FILE" "$MANAGED_FILE"
printf '{"stopped":true}\n'
