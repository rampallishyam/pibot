#!/usr/bin/env bash
# Run the workspace tests inside an arm64 container limited like a Pi 4
# (4 cores, 2 GB RAM). On an x86_64 host this needs Docker with QEMU
# (binfmt / qemu-user-static) so --platform linux/arm64 can execute.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "${ROOT}"

if ! command -v docker >/dev/null 2>&1; then
  echo "docker is required" >&2
  exit 1
fi

docker build --platform linux/arm64 -f docker/Dockerfile -t pibot-arm64-test .
docker run --rm \
  --platform linux/arm64 \
  --memory=2g \
  --cpus=4 \
  pibot-arm64-test
