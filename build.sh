#!/bin/bash

# Builds and runs vista from WSL with the Windows toolchain (cargo.exe). On
# Windows itself, use cargo directly; see README.md.
set -euo pipefail
cd "$(dirname "$0")"

usage() {
  cat << 'EOF'
Usage: ./build.sh <command> [args]

  build [cargo args]  stop any running copy, then build (e.g. --release)
  run [cargo args]    stop any running copy, build, then launch (unelevated)
  check               clippy and tests
  cargo <args>        run any other cargo command

Build output goes to %USERPROFILE%\.cargo-target\vista unless
CARGO_TARGET_DIR is set.
EOF
}

# Build on the Windows drive: building into \\wsl.localhost is slow and hits
# file-locking issues. WSLENV passes the variable through to cargo.exe.
if [[ -z ${CARGO_TARGET_DIR:-} ]]; then
  win_profile=$(cd /mnt/c && cmd.exe /c 'echo %USERPROFILE%' 2> /dev/null | tr -d '\r')
  export CARGO_TARGET_DIR="$win_profile\\.cargo-target\\vista"
fi
case ":${WSLENV:-}:" in
  *:CARGO_TARGET_DIR:*) ;;
  *) export WSLENV="${WSLENV:+$WSLENV:}CARGO_TARGET_DIR" ;;
esac

# Windows won't replace a running exe. An elevated copy can't be stopped from
# here; stop it from an elevated prompt or Task Manager.
stop_running() {
  if tasklist.exe /FI 'IMAGENAME eq vista.exe' 2> /dev/null | grep -q vista.exe; then
    if ! taskkill.exe /IM vista.exe /F < /dev/null > /dev/null 2>&1; then
      echo "vista.exe is running elevated; stop it as administrator first." >&2
      exit 1
    fi
    sleep 0.5
  fi
}

profile() {
  local arg
  for arg in "$@"; do
    if [[ $arg == --release ]]; then
      echo release
      return
    fi
  done
  echo debug
}

command=${1:-help}
shift || true
case $command in
  build)
    stop_running
    cargo.exe build "$@"
    ;;
  run)
    stop_running
    cargo.exe build "$@"
    cmd.exe /c start "" "$CARGO_TARGET_DIR\\$(profile "$@")\\vista.exe" < /dev/null > /dev/null 2>&1
    ;;
  check)
    cargo.exe clippy --all-targets -- -D warnings
    cargo.exe test
    ;;
  cargo)
    cargo.exe "$@"
    ;;
  help | -h | --help)
    usage
    ;;
  *)
    usage >&2
    exit 1
    ;;
esac
