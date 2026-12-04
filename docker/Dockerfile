# arm64 test image sized for a Raspberry Pi 4 class machine.
# Build and run with scripts/test-arm64.sh:
#   docker build --platform linux/arm64 -f docker/Dockerfile -t pibot-arm64-test .
#   docker run --rm --platform linux/arm64 --memory=2g --cpus=4 pibot-arm64-test
FROM --platform=linux/arm64 rust:1-bookworm

WORKDIR /usr/src/pibot
COPY . .
RUN cargo test --workspace --no-run
CMD ["cargo", "test", "--workspace"]
