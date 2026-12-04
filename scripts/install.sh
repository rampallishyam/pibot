#!/usr/bin/env bash
# Install the pibot binary, a starter config, and a user systemd unit.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PREFIX="${PREFIX:-${HOME}/.local}"
CONFIG_HOME="${XDG_CONFIG_HOME:-${HOME}/.config}"
DATA_HOME="${XDG_DATA_HOME:-${HOME}/.local/share}"

cargo build --release --manifest-path "${ROOT}/Cargo.toml" -p pibot-cli
install -d "${PREFIX}/bin"
install -m 0755 "${ROOT}/target/release/pibot" "${PREFIX}/bin/pibot"

install -d "${CONFIG_HOME}/pibot" "${DATA_HOME}/pibot"
if [[ ! -f "${CONFIG_HOME}/pibot/config.toml" ]]; then
  install -m 0600 "${ROOT}/packaging/config.example.toml" "${CONFIG_HOME}/pibot/config.toml"
  echo "wrote ${CONFIG_HOME}/pibot/config.toml"
fi

UNIT_DIR="${CONFIG_HOME}/systemd/user"
install -d "${UNIT_DIR}"
sed "s|@BIN@|${PREFIX}/bin/pibot|g" "${ROOT}/packaging/pibot.service" > "${UNIT_DIR}/pibot.service"

echo "installed ${PREFIX}/bin/pibot"
echo "start it with: systemctl --user enable --now pibot"
echo "or, in the foreground: ${PREFIX}/bin/pibot daemon"
