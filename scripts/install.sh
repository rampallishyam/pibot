#!/usr/bin/env bash
# Install the pibot binary, a starter config, and a user systemd unit.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PREFIX="${PREFIX:-${HOME}/.local}"
CONFIG_HOME="${XDG_CONFIG_HOME:-${HOME}/.config}"
DATA_HOME="${XDG_DATA_HOME:-${HOME}/.local/share}"
WITH_MOCK=0
for arg in "$@"; do
  case "${arg}" in
    --with-mock) WITH_MOCK=1 ;;
    *)
      echo "unknown argument: ${arg}" >&2
      echo "usage: $0 [--with-mock]" >&2
      exit 2
      ;;
  esac
done
if [[ "${INSTALL_MOCK:-0}" == "1" ]]; then
  WITH_MOCK=1
fi

PACKAGES=(-p pibot-cli)
if [[ "${WITH_MOCK}" == "1" ]]; then
  PACKAGES+=(-p pibot-mock-agent)
fi
cargo build --release --manifest-path "${ROOT}/Cargo.toml" "${PACKAGES[@]}"
install -d "${PREFIX}/bin"
install -m 0755 "${ROOT}/target/release/pibot" "${PREFIX}/bin/pibot"
if [[ "${WITH_MOCK}" == "1" ]]; then
  install -m 0755 "${ROOT}/target/release/mock-acp-agent" "${PREFIX}/bin/mock-acp-agent"
fi

install -d "${CONFIG_HOME}/pibot" "${DATA_HOME}/pibot"
if [[ ! -f "${CONFIG_HOME}/pibot/config.toml" ]]; then
  install -m 0600 "${ROOT}/packaging/config.example.toml" "${CONFIG_HOME}/pibot/config.toml"
  echo "wrote ${CONFIG_HOME}/pibot/config.toml"
fi

UNIT_DIR="${CONFIG_HOME}/systemd/user"
install -d "${UNIT_DIR}"
sed "s|^ExecStart=@BIN@ daemon|ExecStart=${PREFIX}/bin/pibot daemon|" \
  "${ROOT}/packaging/pibot.service" > "${UNIT_DIR}/pibot.service"

echo "installed ${PREFIX}/bin/pibot"
echo "start it with: systemctl --user enable --now pibot"
echo "or, in the foreground: ${PREFIX}/bin/pibot daemon"
echo "on first start the daemon writes an API token to ${DATA_HOME}/pibot/api-token (mode 0600)"
echo "the pibot CLI reads that file; the web UI needs ?access_token=<token>"
