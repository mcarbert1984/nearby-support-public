FROM rust:bookworm AS build
WORKDIR /build
RUN apt-get update \
    && apt-get install -y --no-install-recommends pkg-config libwayland-dev libxkbcommon-dev \
    && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --locked --release --bin nearby-relay

FROM debian:bookworm-slim
COPY --from=build /build/target/release/nearby-relay /usr/local/bin/nearby-relay
USER 65534:65534
EXPOSE 47685/tcp
ENTRYPOINT ["/usr/local/bin/nearby-relay", "0.0.0.0:47685"]
