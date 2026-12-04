#!/bin/bash

# Builds and runs vista from WSL with the Windows toolchain (cargo.exe). On
# Windows itself, use cargo directly; see README.md.
set -euo pipefail
cd "$(dirname "$0")"

usage() {
  cat << 'EOF'
Usage: ./dev.sh <command> [args]

  build [cargo args]  stop any running copy, build, then print the exe path
                      (e.g. --release or -r)
  start [--admin] [cargo args]
                      stop any running copy, build, then launch; unelevated,
                      or as administrator with --admin (a UAC prompt)
  stop [--admin]      stop any running copy; --admin can stop an elevated
                      one (a UAC prompt)
  dist                release builds without logging, to
                      dist/vista-{x64,arm64}.exe
  check               formatting, clippy and tests
  cargo <args>        run any other cargo command

Build output goes to %USERPROFILE%\.cargo-target\vista unless
CARGO_TARGET_DIR is set.
EOF
}

# Windows programs start in the Windows session of the interop socket named
# by WSL_INTEROP. A shell without one (e.g. not started from a Windows
# terminal) falls back to the WSL service's, in session 0, where there is no
# desktop for vista to open on or take a hotkey from. Borrow the socket of an
# interactive session's terminal instead, if there is one.
interactive() {
  (cd /mnt/c && timeout 10 powershell.exe -NoProfile -Command \
    'exit [int](-not [Environment]::UserInteractive)' < /dev/null > /dev/null 2>&1)
}
if [[ -z ${WSL_INTEROP:-} || ! -S $WSL_INTEROP ]]; then
  for socket in $(ls -t /run/WSL/*_interop 2> /dev/null); do
    if WSL_INTEROP=$socket interactive; then
      export WSL_INTEROP=$socket
      break
    fi
  done
fi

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

# Windows won't replace a running exe. An elevated copy can only be stopped
# as administrator: with --admin that's an elevated taskkill, behind a UAC
# prompt.
stop_running() {
  if tasklist.exe /FI 'IMAGENAME eq vista.exe' 2> /dev/null | grep -q vista.exe; then
    if ! taskkill.exe /IM vista.exe /F < /dev/null > /dev/null 2>&1; then
      if ! $admin; then
        echo "vista.exe is running elevated; stop it with --admin, or as administrator." >&2
        exit 1
      fi
      if ! powershell.exe -NoProfile -Command \
        "Start-Process taskkill.exe -Verb RunAs -WindowStyle Hidden -Wait -ArgumentList '/IM vista.exe /F'" \
        < /dev/null > /dev/null 2>&1; then
        echo "Couldn't stop the elevated vista.exe (UAC prompt declined?)." >&2
        exit 1
      fi
    fi
    sleep 0.5
  fi
}

# The directory cargo builds into for the given arguments.
profile() {
  local arg prev= name=dev
  for arg in "$@"; do
    case $arg in
      --release | -r) name=release ;;
      --profile=*) name=${arg#--profile=} ;;
      *) if [[ $prev == --profile ]]; then name=$arg; fi ;;
    esac
    prev=$arg
  done
  case $name in
    dev | test) echo debug ;;
    bench) echo release ;;
    *) echo "$name" ;;
  esac
}

exe_path() {
  echo "$CARGO_TARGET_DIR\\$(profile "$@")\\vista.exe"
}

# dist builds go to their own target dir so they don't keep invalidating the
# normal (logging) release build.
dist_dir="$CARGO_TARGET_DIR-dist"
dist_targets=(x64:x86_64-pc-windows-msvc arm64:aarch64-pc-windows-msvc)

dist() {
  local installed entry profile user out
  installed=$(rustup.exe target list --installed | tr -d '\r')
  for entry in "${dist_targets[@]}"; do
    if ! grep -qx "${entry#*:}" <<< "$installed"; then
      echo "Missing Rust target; run: rustup target add ${entry#*:}" >&2
      exit 1
    fi
  done
  profile=$(cd /mnt/c && cmd.exe /c 'echo %USERPROFILE%' 2> /dev/null | tr -d '\r')
  user=$(cd /mnt/c && cmd.exe /c 'echo %USERNAME%' 2> /dev/null | tr -d '\r')
  mkdir -p dist
  for entry in "${dist_targets[@]}"; do
    # Strip the user profile from dependency source paths (kept for panic
    # messages), and have the linker derive its timestamp from the content,
    # so builds are reproducible and don't contain the Windows username.
    CARGO_TARGET_DIR="$dist_dir" \
      RUSTFLAGS="--remap-path-prefix=$profile\\.cargo\\registry\\src=/cargo/registry/src -C link-arg=/Brepro" \
      WSLENV="$WSLENV:RUSTFLAGS" \
      cargo.exe build --release --no-default-features --target "${entry#*:}"
    out="dist/vista-${entry%%:*}.exe"
    cp "$(wslpath -u "$dist_dir\\${entry#*:}\\release\\vista.exe")" "$out"
    # grep -c rather than -q: -q exits at the first match, which kills
    # strings with SIGPIPE, and under pipefail that counts as no match.
    if strings -a "$out" | grep -ciF "$user" > /dev/null ||
      strings -a -el "$out" | grep -ciF "$user" > /dev/null; then
      echo "$out contains the Windows username" >&2
      exit 1
    fi
    echo "$out"
  done
}

command=${1:-help}
shift || true
# --admin, for start and stop, is ours; everything else goes to cargo.
admin=false
args=()
for arg in "$@"; do
  if [[ $arg == --admin ]]; then
    admin=true
  else
    args+=("$arg")
  fi
done
set -- ${args[@]+"${args[@]}"}
case $command in
  build)
    stop_running
    cargo.exe build "$@"
    exe_path "$@"
    ;;
  start)
    # Before stopping a copy that is running where this one couldn't.
    if ! interactive; then
      echo "This shell's Windows session has no desktop, so vista can't start from it." >&2
      echo "Run this from a terminal opened on the Windows desktop." >&2
      exit 1
    fi
    stop_running
    cargo.exe build "$@"
    if $admin; then
      if ! powershell.exe -NoProfile -Command "Start-Process -FilePath '$(exe_path "$@")' -Verb RunAs" \
        < /dev/null > /dev/null 2>&1; then
        echo "Couldn't start vista as administrator (UAC prompt declined?)." >&2
        exit 1
      fi
    else
      powershell.exe -NoProfile -Command "Start-Process -FilePath '$(exe_path "$@")'" < /dev/null > /dev/null 2>&1
    fi
    ;;
  stop)
    stop_running
    ;;
  dist)
    dist
    ;;
  check)
    cargo.exe fmt --check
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
