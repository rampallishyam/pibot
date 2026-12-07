#!/bin/sh
# Install the latest pibot release binary.
# Detects the CPU, downloads the matching build, checks its SHA-256, and
# installs to /usr/local/bin when that directory is writable, otherwise
# ~/.local/bin.
#
# POSIX sh: runs the same under dash (Debian, Raspberry Pi OS) and bash.
#
#   curl -fsSL https://raw.githubusercontent.com/rampallishyam/pibot/main/install.sh | sh
#
# PIBOT_VERSION=v0.1.0 selects a tag. PIBOT_REPO overrides the GitHub repo.
# PREFIX=/opt installs to $PREFIX/bin.
set -eu

REPO="${PIBOT_REPO:-rampallishyam/pibot}"

case "$(uname -s)" in
  Linux) ;;
  *)
    echo "pibot release binaries are Linux only ($(uname -s))" >&2
    exit 1
    ;;
esac

case "$(uname -m)" in
  x86_64 | amd64) target="x86_64-unknown-linux-gnu" ;;
  aarch64 | arm64) target="aarch64-unknown-linux-gnu" ;;
  *)
    echo "unsupported architecture: $(uname -m)" >&2
    exit 1
    ;;
esac

if [ -n "${PREFIX:-}" ]; then
  bin_dir="${PREFIX}/bin"
elif [ -d /usr/local/bin ] && [ -w /usr/local/bin ]; then
  bin_dir="/usr/local/bin"
else
  bin_dir="${HOME}/.local/bin"
fi

tmpdir="$(mktemp -d)"
trap 'rm -rf "${tmpdir}"' EXIT
# dash skips the EXIT trap when killed by a signal; exit so cleanup runs.
trap 'exit 1' HUP INT TERM

if [ -n "${PIBOT_VERSION:-}" ]; then
  tag="${PIBOT_VERSION}"
else
  # No pipefail in POSIX sh: fetch to a file so a curl failure is caught.
  api="https://api.github.com/repos/${REPO}/releases/latest"
  if ! curl -fsSL "${api}" -o "${tmpdir}/latest.json"; then
    echo "could not query ${api}" >&2
    exit 1
  fi
  tag="$(
    sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' \
      "${tmpdir}/latest.json" | head -n 1
  )"
fi
if [ -z "${tag}" ]; then
  echo "could not find a pibot release in ${REPO}" >&2
  exit 1
fi

name="pibot-${target}"
base="https://github.com/${REPO}/releases/download/${tag}"

echo "downloading ${tag} (${target})"
curl -fsSL "${base}/${name}" -o "${tmpdir}/${name}"
curl -fsSL "${base}/${name}.sha256" -o "${tmpdir}/${name}.sha256"
(
  cd "${tmpdir}"
  sha256sum -c "${name}.sha256"
)

install -d "${bin_dir}"
install -m 0755 "${tmpdir}/${name}" "${bin_dir}/pibot"
echo "installed ${bin_dir}/pibot (${tag})"
echo "first start writes an API token to ~/.local/share/pibot/api-token (mode 0600)"
echo "run: ${bin_dir}/pibot daemon"
