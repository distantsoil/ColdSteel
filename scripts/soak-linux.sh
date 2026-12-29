#!/usr/bin/env bash
# ColdSteel Linux/CachyOS soak test.
#
# SAFETY / STATE:
#   This script does NOT start, stop, or kill the desktop GUI, the base station,
#   or the mixer daemon. It exercises documented `coldsteel mix`, `profile`, and
#   `preset` CLI commands against an already-running `coldsteel mix run` daemon.
#   Runtime state is temporary: mixer.json and presets.json are backed up before
#   any edit and restored atomically on exit (including failures/signals). If
#   restoration fails, the script keeps the backups and prints their location.
#   The temporary soak profile is deleted. Do not run it concurrently with
#   another process that edits the same configuration directory.
#
# USAGE:
#   scripts/soak-linux.sh [DURATION_SECONDS] [--interval SECONDS] [--reconnect-check]
#
#   DURATION_SECONDS   Total soak duration, default 3600 (also SOAK_DURATION).
#   --interval SECONDS Pause between cycles, default 1 (also SOAK_INTERVAL).
#   --reconnect-check  Run one graph-rebuild/recovery probe and exit (no soak loop).
#   -h, --help         Show this help.
#
# ENVIRONMENT:
#   COLDSTEEL_BIN       Binary to invoke (default: coldsteel on PATH, then
#                       target/release/coldsteel, then target/debug/coldsteel).
#   COLDSTEEL_CONFIG_DIR Configuration directory (default: XDG_CONFIG_HOME or
#                       ~/.config plus /coldsteel), matching the daemon's dir.
#   COLDSTEEL_MIX_LOG   Daemon stderr log, default /tmp/coldsteel-mix.log. Start
#                       the daemon as `coldsteel mix run 2>/tmp/coldsteel-mix.log`
#                       to use the file. If the file is absent, the active
#                       coldsteel-mixer.service user journal is used instead.
#
# WHAT IT CHECKS:
#   * daemon PID from $COLDSTEEL_CONFIG_DIR/mixer.lock is alive and is ColdSteel
#   * ColdSteel PipeWire sinks exist and the daemon's private `pipewire` child
#     is alive
#   * toggling spatial aux on and applying a saved baseline profile triggers
#     "rebuilding mixer graph", restarts the private pipewire child, and the
#     nodes recover after each rebuild (reconnect/soak check without hardware)
#   * documented state edits (`mix volume`, `mix balance`, temporary preset
#     save/delete) do not kill the daemon or graph
#   * daemon log lines emitted during the run contain no rebuild/exit failures
#   * exits nonzero on any failed command, failed recovery, or log error.

set -u
set -o pipefail

usage() {
  sed -n '2,/^set -u$/p' "${BASH_SOURCE[0]}" | sed '$d' | sed 's/^# \{0,1\}//'
}

DURATION="${SOAK_DURATION:-3600}"
INTERVAL="${SOAK_INTERVAL:-1}"
RECONNECT_ONLY=0

while (($#)); do
  case "$1" in
    -h|--help)
      usage
      exit 0
      ;;
    --interval)
      if (($# < 2)); then
        echo "error: --interval requires a value" >&2
        exit 2
      fi
      INTERVAL="$2"
      shift 2
      ;;
    --interval=*)
      INTERVAL="${1#*=}"
      shift
      ;;
    --reconnect-check)
      RECONNECT_ONLY=1
      shift
      ;;
    ''|*[!0-9]*)
      echo "error: unknown or non-numeric argument: $1" >&2
      usage >&2
      exit 2
      ;;
    *)
      DURATION="$1"
      shift
      ;;
  esac
done

if [[ ! "$DURATION" =~ ^[0-9]+$ ]] || [[ ! "$INTERVAL" =~ ^[0-9]+$ ]]; then
  echo "error: DURATION and --interval must be integers" >&2
  exit 2
fi
if ((RECONNECT_ONLY == 0 && DURATION < 1)); then
  echo "error: DURATION must be a positive integer number of seconds" >&2
  exit 2
fi
if ((INTERVAL < 1)); then
  echo "error: --interval must be a positive integer number of seconds" >&2
  exit 2
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"

if [[ -n "${COLDSTEEL_BIN:-}" ]]; then
  BIN="$COLDSTEEL_BIN"
elif command -v coldsteel >/dev/null 2>&1; then
  BIN="$(command -v coldsteel)"
elif [[ -x "$REPO_DIR/target/release/coldsteel" ]]; then
  BIN="$REPO_DIR/target/release/coldsteel"
elif [[ -x "$REPO_DIR/target/debug/coldsteel" ]]; then
  BIN="$REPO_DIR/target/debug/coldsteel"
else
  echo "error: coldsteel binary not found; set COLDSTEEL_BIN or install/build it" >&2
  exit 1
fi

if [[ ! -x "$BIN" ]] && ! command -v "$BIN" >/dev/null 2>&1; then
  echo "error: COLDSTEEL_BIN is not executable: $BIN" >&2
  exit 1
fi
if ! command -v pactl >/dev/null 2>&1; then
  echo "error: pactl is required (PipeWire pulse compatibility)" >&2
  exit 1
fi

CONFIG_DIR="${COLDSTEEL_CONFIG_DIR:-${XDG_CONFIG_HOME:-$HOME/.config}/coldsteel}"
export COLDSTEEL_CONFIG_DIR="$CONFIG_DIR"
MIXER_JSON="$CONFIG_DIR/mixer.json"
PRESETS_JSON="$CONFIG_DIR/presets.json"
MIXER_LOCK="$CONFIG_DIR/mixer.lock"
LOG="${COLDSTEEL_MIX_LOG:-/tmp/coldsteel-mix.log}"

LOG_SOURCE=""
if [[ -f "$LOG" && -r "$LOG" ]]; then
  LOG_SOURCE="file"
elif command -v systemctl >/dev/null 2>&1 \
  && command -v journalctl >/dev/null 2>&1 \
  && systemctl --user is-active --quiet coldsteel-mixer.service 2>/dev/null; then
  LOG_SOURCE="journal"
else
  echo "error: daemon log $LOG not found and coldsteel-mixer.service is not active." >&2
  echo "       Start the daemon with stderr redirected to $LOG, or set COLDSTEEL_MIX_LOG." >&2
  exit 1
fi

log() {
  printf '[soak %s] %s\n' "$(date '+%H:%M:%S')" "$*"
}

FAILURES=0
record_failure() {
  FAILURES=$((FAILURES + 1))
  printf '[soak %s] FAIL: %s\n' "$(date '+%H:%M:%S')" "$*" >&2
}

# ---------------------------------------------------------------- log capture

if [[ "$LOG_SOURCE" == "file" ]]; then
  LOG_START_LINE="$(wc -l < "$LOG" | tr -d ' ')"
  LOG_START_TIME=""
  LOG_START_CURSOR=""
else
  LOG_START_LINE=0
  LOG_START_TIME="$(date '+%Y-%m-%d %H:%M:%S')"
  LOG_START_CURSOR="$(journalctl --user -u coldsteel-mixer.service -n 1 \
    --show-cursor --no-pager -o cat 2>/dev/null \
    | sed -n 's/^-- cursor: //p' | tail -n 1)"
fi

read_since_start() {
  if [[ "$LOG_SOURCE" == "file" ]]; then
    tail -n +$((LOG_START_LINE + 1)) "$LOG" 2>/dev/null || true
  elif [[ -n "$LOG_START_CURSOR" ]]; then
    journalctl --user -u coldsteel-mixer.service --after-cursor "$LOG_START_CURSOR" \
      --no-pager -o cat 2>/dev/null || true
  else
    journalctl --user -u coldsteel-mixer.service --since "$LOG_START_TIME" \
      --no-pager -o cat 2>/dev/null || true
  fi
}

log_total() {
  if [[ "$LOG_SOURCE" == "file" ]]; then
    wc -l < "$LOG" | tr -d ' '
  else
    read_since_start | wc -l | tr -d ' '
  fi
}

LOG_OFFSET="$(log_total)"
read_new_log() {
  if [[ "$LOG_SOURCE" == "file" ]]; then
    tail -n +$((LOG_OFFSET + 1)) "$LOG" 2>/dev/null || true
  else
    read_since_start | tail -n +$((LOG_OFFSET + 1)) || true
  fi
}
advance_log() {
  LOG_OFFSET="$(log_total)"
}

wait_for_log() {
  local pattern="$1" timeout="$2" deadline
  deadline=$(($(date +%s) + timeout))
  while :; do
    if read_new_log | grep -E -- "$pattern" >/dev/null; then
      advance_log
      return 0
    fi
    if (($(date +%s) >= deadline)); then
      return 1
    fi
    sleep 0.2
  done
}

# ---------------------------------------------------------------- runtime checks

daemon_pid() {
  local pid=""
  if [[ -r "$MIXER_LOCK" ]]; then
    pid="$(tr -cd '0-9' < "$MIXER_LOCK")"
  fi
  if [[ -z "$pid" ]] || ! kill -0 "$pid" 2>/dev/null; then
    return 1
  fi
  if [[ -r "/proc/$pid/cmdline" ]]; then
    if ! tr '\0' ' ' < "/proc/$pid/cmdline" | grep -q 'coldsteel'; then
      return 1
    fi
  fi
  printf '%s\n' "$pid"
}

graph_child_pid() {
  local dpid="$1"
  if command -v pgrep >/dev/null 2>&1; then
    pgrep -P "$dpid" -x pipewire 2>/dev/null | head -n 1 || true
  else
    ps --ppid "$dpid" -o pid=,comm= 2>/dev/null \
      | awk '$2 ~ /^pipewire/ {print $1; exit}'
  fi
}

nodes_present() {
  local sinks name
  sinks="$(pactl list short sinks 2>/dev/null)" || return 1
  for name in coldsteel_game coldsteel_chat coldsteel_media coldsteel_aux; do
    if ! printf '%s\n' "$sinks" | awk -v n="$name" '$2 == n {found = 1} END {exit !found}'; then
      return 1
    fi
  done
  return 0
}

verify_runtime() {
  local dpid child
  if ! dpid="$(daemon_pid)"; then
    record_failure "mixer daemon is not running (lock: $MIXER_LOCK)"
    return 1
  fi
  child="$(graph_child_pid "$dpid")"
  if [[ -z "$child" ]]; then
    record_failure "daemon $dpid has no private pipewire child"
    return 1
  fi
  if ! nodes_present; then
    record_failure "ColdSteel mixer sinks are missing from pactl"
    return 1
  fi
  return 0
}

wait_graph_healthy() {
  local timeout="$1" deadline dpid child
  deadline=$(($(date +%s) + timeout))
  while :; do
    if dpid="$(daemon_pid)" \
      && child="$(graph_child_pid "$dpid")" \
      && [[ -n "$child" ]] \
      && nodes_present; then
      return 0
    fi
    if (($(date +%s) >= deadline)); then
      return 1
    fi
    sleep 0.2
  done
}

wait_child_change() {
  local dpid="$1" old="$2" timeout="$3" deadline current
  deadline=$(($(date +%s) + timeout))
  while :; do
    current="$(graph_child_pid "$dpid")"
    if [[ -n "$current" && "$current" != "$old" ]]; then
      return 0
    fi
    if ! kill -0 "$dpid" 2>/dev/null; then
      return 1
    fi
    if (($(date +%s) >= deadline)); then
      return 1
    fi
    sleep 0.2
  done
}

# ---------------------------------------------------------------- state backup

BACKUP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/coldsteel-soak.XXXXXX")" || {
  echo "error: could not create backup directory" >&2
  exit 1
}
HAD_MIXER=0
HAD_PRESETS=0
if [[ -f "$MIXER_JSON" ]]; then
  cp -p "$MIXER_JSON" "$BACKUP_DIR/mixer.json" || {
    echo "error: could not back up $MIXER_JSON" >&2
    rm -rf "$BACKUP_DIR"
    exit 1
  }
  HAD_MIXER=1
fi
if [[ -f "$PRESETS_JSON" ]]; then
  cp -p "$PRESETS_JSON" "$BACKUP_DIR/presets.json" || {
    echo "error: could not back up $PRESETS_JSON" >&2
    rm -rf "$BACKUP_DIR"
    exit 1
  }
  HAD_PRESETS=1
fi

RUN_ID="$(date +%s)-$$"
TEMP_PROFILE="soak-$RUN_ID"
TEMP_PRESET="Soak $RUN_ID"
PROFILE_CREATED=0

restore_file() {
  local backup="$1" target="$2" had="$3" tmp
  if ((had)); then
    tmp="$(mktemp "${target}.soak-restore.XXXXXX")" || return 1
    if ! cp -p "$backup" "$tmp" || ! mv -fT "$tmp" "$target"; then
      rm -f "$tmp"
      return 1
    fi
  else
    rm -f "$target"
  fi
}

cleanup() {
  local status=$? restore_failed=0
  trap - EXIT
  trap '' INT TERM
  if ((PROFILE_CREATED)); then
    "$BIN" profile delete "$TEMP_PROFILE" >/dev/null 2>&1 || true
  fi
  restore_file "$BACKUP_DIR/mixer.json" "$MIXER_JSON" "$HAD_MIXER" || restore_failed=1
  restore_file "$BACKUP_DIR/presets.json" "$PRESETS_JSON" "$HAD_PRESETS" || restore_failed=1
  if ((restore_failed)); then
    printf 'error: could not restore configuration; backups kept at %s\n' "$BACKUP_DIR" >&2
    ((status != 0)) || status=1
  else
    rm -rf "$BACKUP_DIR"
  fi
  if ((status == 0)); then
    log "RESULT: PASSED"
  else
    log "RESULT: FAILED"
  fi
  exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# ---------------------------------------------------------------- cycle

run_cycle() {
  local cycle="$1" dpid old_child new_child vol bal
  if ! dpid="$(daemon_pid)"; then
    record_failure "cycle $cycle: daemon is not running"
    return 1
  fi
  old_child="$(graph_child_pid "$dpid")"
  if [[ -z "$old_child" ]]; then
    record_failure "cycle $cycle: private pipewire child missing before rebuild"
    return 1
  fi
  advance_log

  # Graph edit 1: spatial aux on must trigger a rebuild and restart the graph.
  if ! "$BIN" mix spatial aux on >/dev/null; then
    record_failure "cycle $cycle: coldsteel mix spatial aux on failed"
    return 1
  fi
  if ! wait_for_log 'rebuilding mixer graph' 15; then
    record_failure "cycle $cycle: no rebuild log line after spatial aux on"
    return 1
  fi
  if ! wait_child_change "$dpid" "$old_child" 15; then
    record_failure "cycle $cycle: pipewire child did not restart after spatial aux on"
    return 1
  fi
  if ! wait_graph_healthy 10; then
    record_failure "cycle $cycle: graph not healthy after spatial aux on"
    return 1
  fi
  if ! verify_runtime; then
    return 1
  fi

  # Documented live state edits while the graph is up.
  vol=$((40 + cycle % 40))
  if ! "$BIN" mix volume media "$vol" >/dev/null; then
    record_failure "cycle $cycle: coldsteel mix volume media $vol failed"
    return 1
  fi
  bal=$(((cycle * 7) % 61 - 30))
  if ! "$BIN" mix balance "$bal" >/dev/null; then
    record_failure "cycle $cycle: coldsteel mix balance $bal failed"
    return 1
  fi

  # Temporary preset library edit (backed up and restored on exit).
  if ! "$BIN" preset save game "$TEMP_PRESET" --overwrite >/dev/null; then
    record_failure "cycle $cycle: temporary preset save failed"
    return 1
  fi
  if ! "$BIN" preset delete game "$TEMP_PRESET" >/dev/null; then
    record_failure "cycle $cycle: temporary preset delete failed"
    return 1
  fi

  # Graph edit 2: applying the baseline profile restores spatial aux off and
  # exercises profile apply, another rebuild, and graph recovery.
  if ! dpid="$(daemon_pid)"; then
    record_failure "cycle $cycle: daemon exited during state edits"
    return 1
  fi
  old_child="$(graph_child_pid "$dpid")"
  if [[ -z "$old_child" ]]; then
    record_failure "cycle $cycle: private pipewire child missing before profile apply"
    return 1
  fi
  advance_log
  if ! "$BIN" profile apply "$TEMP_PROFILE" >/dev/null; then
    record_failure "cycle $cycle: coldsteel profile apply $TEMP_PROFILE failed"
    return 1
  fi
  if ! wait_for_log 'rebuilding mixer graph' 15; then
    record_failure "cycle $cycle: no rebuild log line after profile apply"
    return 1
  fi
  if ! wait_child_change "$dpid" "$old_child" 15; then
    record_failure "cycle $cycle: pipewire child did not restart after profile apply"
    return 1
  fi
  if ! wait_graph_healthy 10; then
    record_failure "cycle $cycle: graph not healthy after profile apply"
    return 1
  fi
  if ! verify_runtime; then
    return 1
  fi
  return 0
}

# ---------------------------------------------------------------- main

log "binary: $BIN"
log "config: $CONFIG_DIR"
if [[ "$LOG_SOURCE" == "file" ]]; then
  log "daemon log: $LOG"
else
  log "daemon log: journalctl --user -u coldsteel-mixer.service --since $LOG_START_TIME"
fi
if ((RECONNECT_ONLY)); then
  log "mode: reconnect-check (one graph rebuild/recovery probe)"
else
  log "mode: soak for ${DURATION}s, interval ${INTERVAL}s"
fi

if ! dpid="$(daemon_pid)"; then
  echo "error: ColdSteel mixer daemon is not running (missing live lock $MIXER_LOCK)." >&2
  echo "       Start it first, e.g. coldsteel mix run 2>$LOG &" >&2
  exit 1
fi

# Put spatial aux in a known "off" baseline, wait for any resulting rebuild to
# settle, then snapshot it as the temporary profile applied by every cycle.
dpid="$(daemon_pid)" || exit 1
baseline_child="$(graph_child_pid "$dpid")"
advance_log
if ! "$BIN" mix spatial aux off >/dev/null; then
  echo "error: could not set baseline spatial aux off (is the daemon healthy?)" >&2
  exit 1
fi
if wait_for_log 'rebuilding mixer graph' 2; then
  if [[ -n "$baseline_child" ]]; then
    if ! wait_child_change "$dpid" "$baseline_child" 15; then
      echo "error: baseline spatial off rebuild did not restart the graph" >&2
      exit 1
    fi
  fi
fi
advance_log
if ! wait_graph_healthy 10; then
  echo "error: ColdSteel mixer graph is not healthy at startup" >&2
  exit 1
fi
sleep 0.3
advance_log
if ! "$BIN" profile save "$TEMP_PROFILE" \
  --description 'ColdSteel soak temporary profile' --force --no-device >/dev/null; then
  echo "error: could not save temporary soak profile $TEMP_PROFILE" >&2
  exit 1
fi
PROFILE_CREATED=1

START_TS="$(date +%s)"
END_TS=$((START_TS + DURATION))
CYCLE=0

if ((RECONNECT_ONLY)); then
  CYCLE=1
  if run_cycle "$CYCLE"; then
    log "reconnect-check: OK (cycle $CYCLE)"
  else
    log "reconnect-check: FAILED"
  fi
else
  while (($(date +%s) < END_TS)); do
    CYCLE=$((CYCLE + 1))
    if run_cycle "$CYCLE"; then
      if ((CYCLE % 10 == 0)); then
        dpid="$(daemon_pid || true)"
        log "cycle $CYCLE ok (daemon pid ${dpid:-gone}, graph child $(graph_child_pid "${dpid:-0}"))"
      fi
    else
      log "stopping after failure in cycle $CYCLE"
      break
    fi
    remaining=$((END_TS - $(date +%s)))
    if ((remaining > 0)); then
      if ((INTERVAL < remaining)); then
        sleep "$INTERVAL"
      else
        sleep "$remaining"
      fi
    fi
  done
fi

if ! verify_runtime; then
  :
fi

ERROR_REGEX='graph rebuild failed|PipeWire graph exited|is missing; is the graph running|ignoring invalid mixer state|panicked at|could not (set|save|change|restore|refresh)|ERROR'
errors="$(read_since_start | grep -E -- "$ERROR_REGEX" || true)"
if [[ -n "$errors" ]]; then
  record_failure "daemon log contains error lines:"
  printf '%s\n' "$errors" | head -n 20 >&2
fi

ELAPSED=$(($(date +%s) - START_TS))
log "summary: cycles=$CYCLE elapsed=${ELAPSED}s failures=$FAILURES log_source=$LOG_SOURCE"
if ((FAILURES > 0)); then
  exit 1
fi
exit 0
