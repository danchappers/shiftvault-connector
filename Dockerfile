# ShiftVault Connector: multi-stage build.
#   docker build -t shiftvault-connector .                         (runtime image, for Unraid / any Docker host)
#   docker buildx build --platform linux/arm64 --target binary --output type=local,dest=dist/pi64 .
FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock* ./
COPY printer-core ./printer-core
COPY connector ./connector
RUN cargo build --release -p shiftvault-connector

FROM scratch AS binary
COPY --from=build /src/target/release/shiftvault-connector /shiftvault-connector

FROM debian:bookworm-slim AS runtime
# ffmpeg: needed for Bambu X1 and Anycubic camera pictures.
RUN apt-get update && apt-get install -y --no-install-recommends ffmpeg ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/release/shiftvault-connector /usr/local/bin/shiftvault-connector
ENV SV_DATA_DIR=/data SV_PORT=8787
VOLUME /data
EXPOSE 8787
ENTRYPOINT ["shiftvault-connector"]
