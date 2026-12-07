#!/usr/bin/env bash
# Start pointer-server in the background (same directory as this script).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN="$ROOT/pointer-server"
PID_FILE="$ROOT/.pointer-server.pid"
LOG_FILE="$ROOT/pointer-server.log"

if [[ ! -f "$BIN" ]]; then
  echo "[pointer-server] Binary not found: $BIN" >&2
  exit 1
fi

if [[ -f "$PID_FILE" ]]; then
  pid="$(tr -d '[:space:]' <"$PID_FILE")"
  if [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null; then
    echo "[pointer-server] Already running (PID $pid)."
    exit 0
  fi
  rm -f "$PID_FILE"
fi

cd "$ROOT"
# local 档位在宿主上执行命令，靠 bubblewrap 隔离文件系统视图。缺了它服务照常起
# （容器档位不受影响），但 local 档位会拒绝执行命令——报错要等用户第一次跑命令
# 才出现，所以在这里提前说清楚。只警告，不 exit。
if [[ "$(uname -s)" == "Linux" ]] && ! command -v bwrap >/dev/null 2>&1; then
  echo "[pointer-server] 警告: 未检测到 bubblewrap（bwrap），local 档位将无法执行命令。" >&2
  echo "  Debian/Ubuntu: apt-get install -y bubblewrap" >&2
  echo "  Fedora/RHEL:   dnf install -y bubblewrap" >&2
  echo "  装好后无需重启：30 秒内自动生效。只用 headless/desktop 档位可忽略。" >&2
fi
nohup "$BIN" >>"$LOG_FILE" 2>&1 &
echo "$!" >"$PID_FILE"
echo "[pointer-server] Started (PID $(cat "$PID_FILE"))."
echo "[pointer-server] Log: $LOG_FILE"
