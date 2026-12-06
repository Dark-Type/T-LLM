FROM rust:1.98.0-bookworm AS source
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates

FROM source AS build
RUN cargo build --locked --release -p burmalda-agent

FROM source AS build-telegram
RUN cargo build --locked --release -p burmalda-channels --bin burmalda-telegram

FROM debian:bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 burmalda \
    && useradd --uid 10001 --gid 10001 --no-create-home burmalda \
    && install -d -m 0750 -o burmalda -g burmalda /var/lib/burmalda
USER 10001:10001

FROM runtime AS telegram
COPY --from=build-telegram /src/target/release/burmalda-telegram /usr/local/bin/
ENTRYPOINT ["/usr/local/bin/burmalda-telegram"]

FROM runtime AS agent
COPY --from=build /src/target/release/burmalda-agent /usr/local/bin/
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/burmalda-agent"]
