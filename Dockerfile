FROM rust:1.98.0-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo build --locked --release -p burmalda-agent

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 burmalda \
    && useradd --uid 10001 --gid 10001 --no-create-home burmalda \
    && install -d -m 0750 -o burmalda -g burmalda /var/lib/burmalda
COPY --from=build /src/target/release/burmalda-agent /usr/local/bin/
USER 10001:10001
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/burmalda-agent"]
