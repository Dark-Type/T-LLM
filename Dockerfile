FROM rust:1.98.0-bookworm AS source
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates

FROM source AS build
RUN cargo build --locked --release -p adlamrub-agent

FROM source AS build-telegram
RUN cargo build --locked --release -p adlamrub-channels --bin adlamrub-telegram

FROM debian:bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 adlamrub \
    && useradd --uid 10001 --gid 10001 --no-create-home adlamrub \
    && install -d -m 0750 -o adlamrub -g adlamrub /var/lib/adlamrub
USER 10001:10001

FROM runtime AS telegram
COPY --from=build-telegram /src/target/release/adlamrub-telegram /usr/local/bin/
ENTRYPOINT ["/usr/local/bin/adlamrub-telegram"]

FROM runtime AS agent
COPY --from=build /src/target/release/adlamrub-agent /usr/local/bin/
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/adlamrub-agent"]
