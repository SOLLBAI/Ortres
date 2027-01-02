set -eu
STATE_KEY="$1"
LAUNCHER_ID="${2:-}"
STATE_DIR="$HOME/.t3/ssh-launch/$STATE_KEY"
DEFAULT_SERVER_HOME="$HOME/.t3"
DEFAULT_RUNTIME_FILE="$DEFAULT_SERVER_HOME/userdata/server-runtime.json"
PORT_FILE="$STATE_DIR/port"
PID_FILE="$STATE_DIR/pid"
MANAGED_FILE="$STATE_DIR/managed"
LOG_FILE="$STATE_DIR/server.log"
RUNNER_FILE="$STATE_DIR/run-t3.sh"
RUNNER_NEXT="$STATE_DIR/run-t3.next.$$"
LAUNCH_LOCK="$DEFAULT_SERVER_HOME/ssh-launch/.launch.lock"
LAUNCH_BREAK_LOCK="$LAUNCH_LOCK.break"
if [ -L "$HOME/.t3" ] && [ ! -e "$HOME/.t3" ]; then
  (cd "$HOME" && mkdir -p "$(readlink .t3)")
fi
mkdir -p "$STATE_DIR"
# The state directory and log are for their owner only. A umask set here would reach the server.
chmod 700 "$STATE_DIR"
cleanup_launch() {
  rm -f "$RUNNER_NEXT"
  for OWNED_LOCK in "$LAUNCH_LOCK" "$LAUNCH_BREAK_LOCK"; do
    if [ "$(cat "$OWNED_LOCK" 2>/dev/null || true)" = "$$" ]; then
      rm -f "$OWNED_LOCK"
    fi
  done
}
trap cleanup_launch EXIT
# A dropped SSH session signals the launch (PIPE on its next write); exit so
# the lock is released.
trap 'exit 1' HUP INT PIPE TERM
cat >"$RUNNER_NEXT" <<'SH'
@@T3_RUNNER_SCRIPT@@
SH
chmod 700 "$RUNNER_NEXT"
# The archive ships the helpers below inside the executable. Resolving the runner once here also
# downloads the archive before the port and readiness probes rely on it.
"$RUNNER_NEXT" --version >/dev/null
# Recovery runs under its own lock and re-reads the owner there, so a waiter
# that judged an earlier lock stale cannot remove its successor's lock. No
# launch removes another's recovery lock: only SIGKILL inside these lines
# leaves one behind, and the wait below then fails naming it.
discard_stale_launch_lock() {
  (set -C; printf '%s\n' "$$" >"$LAUNCH_BREAK_LOCK") 2>/dev/null || return 1
  if [ "$(cat "$LAUNCH_LOCK" 2>/dev/null || true)" = "$1" ]; then
    rm -f "$LAUNCH_LOCK"
  fi
  rm -f "$LAUNCH_BREAK_LOCK"
}
# Concurrent launches share this home's owner lock and may share this record.
# Hold the lock from comparing the runner until the server is recorded and
# ready, so a waiting launch reuses that server instead of starting or
# replacing one.
LAUNCH_LOCK_WAITED=0
LAUNCH_LOCK_UNOWNED=0
while ! (set -C; printf '%s\n' "$$" >"$LAUNCH_LOCK") 2>/dev/null; do
  LAUNCH_LOCK_OWNER="$(cat "$LAUNCH_LOCK" 2>/dev/null || true)"
  if [ -n "$LAUNCH_LOCK_OWNER" ]; then
    LAUNCH_LOCK_UNOWNED=0
    if ! kill -0 "$LAUNCH_LOCK_OWNER" 2>/dev/null && discard_stale_launch_lock "$LAUNCH_LOCK_OWNER"; then
      continue
    fi
  else
    LAUNCH_LOCK_UNOWNED=$((LAUNCH_LOCK_UNOWNED + 1))
    if [ "$LAUNCH_LOCK_UNOWNED" -ge 5 ] && discard_stale_launch_lock ""; then
      LAUNCH_LOCK_UNOWNED=0
      continue
    fi
  fi
  if [ "$LAUNCH_LOCK_WAITED" -ge 212 ]; then
    if [ -e "$LAUNCH_BREAK_LOCK" ]; then
      printf 'An Ortres server launch stopped while recovering %s. If no launch is running, delete %s.\n' "$LAUNCH_LOCK" "$LAUNCH_BREAK_LOCK" >&2
    else
      printf 'Another Ortres server launch has held %s for too long.\n' "$LAUNCH_LOCK" >&2
    fi
    exit 1
  fi
  sleep 1
  LAUNCH_LOCK_WAITED=$((LAUNCH_LOCK_WAITED + 1))
done
RUNNER_CHANGED=0
if [ ! -f "$RUNNER_FILE" ] || ! cmp -s "$RUNNER_NEXT" "$RUNNER_FILE"; then
  RUNNER_CHANGED=1
fi
mv "$RUNNER_NEXT" "$RUNNER_FILE"
# Desktops with the same connection details share this record. A server
# another desktop launched is only borrowed: it is neither replaced nor
# claimed here, and that desktop's ID stays on record.
RECORDED_LAUNCHER="$(cat "$STATE_DIR/launcher" 2>/dev/null || true)"
FOREIGN_LAUNCHER=0
if [ -n "$LAUNCHER_ID" ] && [ -n "$RECORDED_LAUNCHER" ] && [ "$RECORDED_LAUNCHER" != "$LAUNCHER_ID" ]; then
  FOREIGN_LAUNCHER=1
elif [ -n "$LAUNCHER_ID" ]; then
  printf '%s\n' "$LAUNCHER_ID" >"$STATE_DIR/launcher"
fi
pick_port() {
  "$RUNNER_FILE" __ssh-helper pick-port "$PORT_FILE" "3773" "200"
}
wait_ready() {
  "$RUNNER_FILE" __ssh-helper wait-ready "$REMOTE_PORT" "$1" "1000"
}
# A newly started server may wait minutes for data migrations before it listens.
# Keep waiting while it is alive, with a progress note, instead of killing it at
# one minute; a server that exited is reported right away.
WAIT_NEW_SERVER_SECONDS=600
wait_for_new_server() {
  WAIT_NEW_SECONDS=0
  while [ "$WAIT_NEW_SECONDS" -lt "$WAIT_NEW_SERVER_SECONDS" ]; do
    if ! server_running "$REMOTE_PID"; then return 1; fi
    if wait_ready "1000"; then
      server_running "$REMOTE_PID" && return 0 || return 1
    fi
    if ! server_running "$REMOTE_PID"; then return 1; fi
    WAIT_NEW_SECONDS=$((WAIT_NEW_SECONDS + 1))
    if [ $((WAIT_NEW_SECONDS % 15)) -eq 0 ]; then
      printf 'The remote Ortres server is still starting; waiting for it to finish upgrading.\n' >&2
    fi
  done
  return 1
}
wait_for_pid_exit() {
  PID_TO_WAIT="$1"
  WAIT_COUNT=0
  while kill -0 "$PID_TO_WAIT" 2>/dev/null && [ "$WAIT_COUNT" -lt 20 ]; do
    WAIT_COUNT=$((WAIT_COUNT + 1))
    sleep 0.1
  done
}
# kill -0 also succeeds for a server that exited but was not reaped yet, so
# a zombie does not count as running. Without ps to tell, trust kill -0.
server_running() {
  [ -n "$1" ] && kill -0 "$1" 2>/dev/null || return 1
  case "$(ps -o stat= -p "$1" 2>/dev/null || true)" in
    *Z*) return 1 ;;
  esac
}
# An older client replacing a same-or-newer server would run below the database's migrations.
keeps_running_server() {
  "$RUNNER_FILE" __ssh-helper keep-server "$DEFAULT_RUNTIME_FILE" "$REMOTE_PID" >/dev/null 2>&1
}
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
# The server publishes its runtime record only after it answers, so one that
# has published and now refuses every connection has closed its listener to
# shut down; a starting server has not published yet. Exit 2 means refused.
managed_server_stopping() {
  [ "$DEFAULT_RUNTIME_PID" = "$REMOTE_PID" ] || return 1
  READY_STATUS=0
  wait_ready "2000" || READY_STATUS=$?
  [ "$READY_STATUS" -eq 2 ]
}
# Both are SQLite locks the OS drops with their holder: a server holds
# server-owner.sqlite, and a boot service holds service-serving.lock from
# before it starts a server, between two of them during its own update, until
# it stops or idles behind another server.
home_owned() {
  "$RUNNER_FILE" __ssh-helper home-owned "$DEFAULT_SERVER_HOME" 2>/dev/null
}
resolve_default_runtime_port() {
  "$RUNNER_FILE" __ssh-helper runtime-port "$DEFAULT_RUNTIME_FILE"
}
# This script ships with the SSH client; older clients do not honor this marker.
update_remaining() {
  "$RUNNER_FILE" __ssh-helper update-remaining "$DEFAULT_SERVER_HOME/runtime/desktop-update-in-progress"
}
REMOTE_PID="$(cat "$PID_FILE" 2>/dev/null || true)"
REMOTE_PORT="$(cat "$PORT_FILE" 2>/dev/null || true)"
REMOTE_MANAGED="$(cat "$MANAGED_FILE" 2>/dev/null || true)"
adopt_default_server() {
DEFAULT_RUNTIME_INFO="$(resolve_default_runtime_port 2>/dev/null || true)"
DEFAULT_RUNTIME_PID=""
DEFAULT_REMOTE_PORT=""
ADOPTED_PID=""
if [ -n "$DEFAULT_RUNTIME_INFO" ]; then
  DEFAULT_RUNTIME_PID="${DEFAULT_RUNTIME_INFO%% *}"
  DEFAULT_REMOTE_PORT="${DEFAULT_RUNTIME_INFO#* }"
fi
# The managed server runs on the default home, so it writes the default
# runtime file too. When that file names the PID this launcher recorded as
# managed, it describes our own server and its real port, not one to adopt.
if [ -n "$DEFAULT_REMOTE_PORT" ] && [ "$REMOTE_MANAGED" = "managed" ] && [ "$DEFAULT_RUNTIME_PID" = "$REMOTE_PID" ]; then
  REMOTE_PORT="$DEFAULT_REMOTE_PORT"
  printf '%s\n' "$REMOTE_PORT" >"$PORT_FILE"
  return 0
elif [ -n "$DEFAULT_REMOTE_PORT" ]; then
  REMOTE_PORT="$DEFAULT_REMOTE_PORT"
  if wait_ready "2000"; then
    ADOPTED_PID="$DEFAULT_RUNTIME_PID"
    if [ "$REMOTE_MANAGED" = "managed" ]; then
      if managed_server_running "$REMOTE_PID"; then
        kill "$REMOTE_PID" 2>/dev/null || true
        wait_for_pid_exit "$REMOTE_PID"
      fi
      REMOTE_PID=""
      REMOTE_PORT="$DEFAULT_REMOTE_PORT"
      REMOTE_MANAGED="external"
      rm -f "$PID_FILE"
      printf '%s\n' "$REMOTE_PORT" >"$PORT_FILE"
      printf 'external\n' >"$MANAGED_FILE"
    else
      printf '%s\n' "$REMOTE_PORT" >"$PORT_FILE"
      printf 'external\n' >"$MANAGED_FILE"
      REMOTE_PID=""
      REMOTE_MANAGED="external"
    fi
    return 0
  else
    REMOTE_PID="$(cat "$PID_FILE" 2>/dev/null || true)"
    REMOTE_PORT="$(cat "$PORT_FILE" 2>/dev/null || true)"
    REMOTE_MANAGED="$(cat "$MANAGED_FILE" 2>/dev/null || true)"
  fi
fi
return 1
}
# Editing a connection's alias, host, user or port changes its key, so the
# adopted server may be one this desktop started under another key. Ownership
# then moves here, leaving one managed record, so updates keep replacing it.
# Another desktop's server stays external. Only this first adoption runs
# before the replace decision, which the previous key's runner settles.
if adopt_default_server && [ -n "$ADOPTED_PID" ] && [ -n "$LAUNCHER_ID" ]; then
  for SIBLING_DIR in "$DEFAULT_SERVER_HOME"/ssh-launch/*; do
    [ "$SIBLING_DIR" != "$STATE_DIR" ] && [ "$(cat "$SIBLING_DIR/managed" 2>/dev/null || true)" = "managed" ] || continue
    [ "$(cat "$SIBLING_DIR/pid" 2>/dev/null || true)" = "$ADOPTED_PID" ] && managed_server_running "$ADOPTED_PID" || continue
    [ "$(cat "$SIBLING_DIR/launcher" 2>/dev/null || true)" = "$LAUNCHER_ID" ] || break
    REMOTE_PID="$ADOPTED_PID"
    REMOTE_MANAGED="managed"
    printf '%s\n' "$REMOTE_PID" >"$PID_FILE"
    printf 'managed\n' >"$MANAGED_FILE"
    printf 'external\n' >"$SIBLING_DIR/managed"
    rm -f "$SIBLING_DIR/pid"
    printf '%s\n' "$LAUNCHER_ID" >"$STATE_DIR/launcher"
    FOREIGN_LAUNCHER=0
    RUNNER_CHANGED=1
    if cmp -s "$RUNNER_FILE" "$SIBLING_DIR/run-t3.sh"; then
      RUNNER_CHANGED=0
    fi
    break
  done
fi
if [ "$REMOTE_MANAGED" = "external" ]; then
  # A server adopted above has just answered. While it is still alive, probing
  # it again could catch a momentary stall and launch a second server beside it.
  if server_running "$ADOPTED_PID"; then
    :
  elif [ -z "$REMOTE_PORT" ] || ! wait_ready "2000"; then
    REMOTE_PID=""
    REMOTE_PORT=""
    REMOTE_MANAGED=""
  fi
elif [ -n "$REMOTE_PORT" ] && managed_server_running "$REMOTE_PID"; then
  # Reconnect owns the local tunnel, not the lifetime of an already running
  # server. A changed runner is the update path and replaces an older server.
  if [ "$RUNNER_CHANGED" -eq 1 ] && [ "$FOREIGN_LAUNCHER" -eq 0 ] && ! keeps_running_server; then
    kill "$REMOTE_PID" 2>/dev/null || true
    wait_for_pid_exit "$REMOTE_PID"
    REMOTE_PID=""
    REMOTE_PORT=""
    REMOTE_MANAGED=""
  elif managed_server_stopping; then
    wait_for_pid_exit "$REMOTE_PID"
    if managed_server_running "$REMOTE_PID"; then
      printf 'The previous remote Ortres server (PID %s) is still shutting down. Retry once it has exited.\n' "$REMOTE_PID" >&2
      exit 1
    fi
    REMOTE_PID=""
    REMOTE_PORT=""
    REMOTE_MANAGED=""
  elif ! wait_ready "60000"; then
    printf 'Remote Ortres server is still running but did not become ready. Retry the connection; the server was left running.\n' >&2
    exit 1
  elif [ "$FOREIGN_LAUNCHER" -eq 1 ]; then
    REMOTE_MANAGED="external"
  fi
else
  REMOTE_PID=""
  REMOTE_PORT=""
  REMOTE_MANAGED=""
fi
# The server may answer long before it publishes its runtime record, or never
# publish one; another alias's launch record still names it. Only one server
# owns the home, so the first live one decides.
if [ -z "$REMOTE_PORT" ] && [ -z "$DEFAULT_RUNTIME_INFO" ]; then
  for SIBLING_DIR in "$DEFAULT_SERVER_HOME"/ssh-launch/*; do
    [ "$SIBLING_DIR" != "$STATE_DIR" ] && [ "$(cat "$SIBLING_DIR/managed" 2>/dev/null || true)" = "managed" ] || continue
    managed_server_running "$(cat "$SIBLING_DIR/pid" 2>/dev/null || true)" || continue
    REMOTE_PORT="$(cat "$SIBLING_DIR/port" 2>/dev/null || true)"
    if [ -n "$REMOTE_PORT" ] && wait_ready "2000"; then
      REMOTE_MANAGED="external"
      rm -f "$PID_FILE"
      printf '%s\n' "$REMOTE_PORT" >"$PORT_FILE"
      printf 'external\n' >"$MANAGED_FILE"
    else
      REMOTE_PORT=""
    fi
    break
  done
fi
if [ -z "$REMOTE_PORT" ]; then
  # The sleep count bounds a host clock that stops advancing.
  UPDATE_WAITED=0
  UPDATE_SAW_MARKER=0
  while [ "$UPDATE_WAITED" -le 60 ]; do
    UPDATE_REMAINING="$(update_remaining 2>/dev/null || true)"
    [ -n "$UPDATE_REMAINING" ] || break
    UPDATE_SAW_MARKER=1
    [ "$UPDATE_WAITED" -lt 60 ] || break
    if adopt_default_server; then break; fi
    REMOTE_PID=""
    REMOTE_PORT=""
    REMOTE_MANAGED=""
    sleep 1
    UPDATE_WAITED=$((UPDATE_WAITED + 1))
  done
  # The desktop clears the marker after publishing runtime, possibly before the first marker read,
  # so refresh once more before falling back. A cleanly stopped server leaves no runtime file.
  if { [ "$UPDATE_SAW_MARKER" -eq 1 ] || [ -f "$DEFAULT_RUNTIME_FILE" ]; } && [ -z "$REMOTE_PORT" ] && ! adopt_default_server; then
    REMOTE_PID=""
    REMOTE_PORT=""
    REMOTE_MANAGED=""
  fi
fi
# A server that holds the home without answering yet is still starting, and a
# boot service holds it between two servers while it updates. A second server
# would lose the home to it or take the home from it, so wait while the home is
# held and start one only once it is free. The managed server an update just
# stopped may still be exiting. The sleep count bounds a host clock that stops.
OWNER_WAITED=0
OWNER_DEADLINE=$(($(date +%s) + 60))
while [ -z "$REMOTE_PORT" ] && ! managed_server_running "$(cat "$PID_FILE" 2>/dev/null || true)" && home_owned; do
  if adopt_default_server; then break; fi
  REMOTE_PID=""
  REMOTE_PORT=""
  REMOTE_MANAGED=""
  if [ "$OWNER_WAITED" -ge 60 ] || [ "$(date +%s)" -ge "$OWNER_DEADLINE" ]; then
    printf 'An Ortres server or boot service holds %s but did not become ready, so no second server was started. Retry once it has started.\n' "$DEFAULT_SERVER_HOME" >&2
    exit 1
  fi
  sleep 1
  OWNER_WAITED=$((OWNER_WAITED + 1))
done
if [ -z "$REMOTE_PORT" ]; then
  REMOTE_PORT="$(pick_port)" || true
  if [ -z "$REMOTE_PORT" ]; then
    printf 'Failed to find an available port on the remote host.\n' >&2
    exit 1
  fi
  # Start this launch's log empty. Unlink rather than truncate: a process from an
  # earlier launch can still hold the old log open and keep writing to it.
  rm -f "$LOG_FILE"
  (umask 077 && : >"$LOG_FILE")
  nohup env ORTRES_NO_BROWSER=1 "$RUNNER_FILE" serve --host 127.0.0.1 --port "$REMOTE_PORT" --base-dir "$DEFAULT_SERVER_HOME" >>"$LOG_FILE" 2>&1 < /dev/null &
  REMOTE_PID="$!"
  printf '%s\n' "$REMOTE_PID" >"$PID_FILE"
  printf '%s\n' "$REMOTE_PORT" >"$PORT_FILE"
  printf 'managed\n' >"$MANAGED_FILE"
  # A stop keeps the launcher file; it must name this server's owner.
  if [ -n "$LAUNCHER_ID" ]; then
    printf '%s\n' "$LAUNCHER_ID" >"$STATE_DIR/launcher"
  else
    rm -f "$STATE_DIR/launcher"
  fi
  if ! wait_for_new_server; then
    printf 'Remote Ortres server did not become ready on 127.0.0.1:%s.\n' "$REMOTE_PORT" >&2
    if [ -s "$LOG_FILE" ]; then
      tail -n 80 "$LOG_FILE" >&2 2>/dev/null || true
    else
      printf 'It wrote nothing to %s, so it exited before producing any output.\n' "$LOG_FILE" >&2
    fi
    if server_running "$REMOTE_PID"; then
      kill "$REMOTE_PID" 2>/dev/null || true
      wait_for_pid_exit "$REMOTE_PID"
    fi
    rm -f "$PID_FILE" "$PORT_FILE" "$MANAGED_FILE"
    exit 1
  fi
  # Keep the lock until another alias's launch can find this server, or it
  # would start a second one that loses the home's owner lock.
  RECORD_DEADLINE=$(($(date +%s) + 10))
  while [ "$(date +%s)" -lt "$RECORD_DEADLINE" ]; do
    DEFAULT_RUNTIME_INFO="$(resolve_default_runtime_port 2>/dev/null || true)"
    [ "${DEFAULT_RUNTIME_INFO%% *}" = "$REMOTE_PID" ] && break
    # A host wrapper can spawn the server instead of replacing itself.
    RUNTIME_PID="${DEFAULT_RUNTIME_INFO%% *}"
    if [ "${DEFAULT_RUNTIME_INFO#* }" = "$REMOTE_PORT" ] && managed_server_running "$RUNTIME_PID"; then
      RUNTIME_ANCESTOR="$RUNTIME_PID"
      while [ -n "$RUNTIME_ANCESTOR" ] && [ "$RUNTIME_ANCESTOR" != "1" ] && [ "$RUNTIME_ANCESTOR" != "$REMOTE_PID" ]; do
        RUNTIME_ANCESTOR="$(ps -o ppid= -p "$RUNTIME_ANCESTOR" 2>/dev/null | tr -d '[:space:]')"
      done
      if [ "$RUNTIME_ANCESTOR" = "$REMOTE_PID" ]; then
        REMOTE_PID="$RUNTIME_PID"
        printf '%s\n' "$REMOTE_PID" >"$PID_FILE"
        break
      fi
    fi
    sleep 0.1
  done
fi
printf '{"remotePort":%s,"serverKind":"%s"}\n' "$REMOTE_PORT" "${REMOTE_MANAGED:-managed}"
