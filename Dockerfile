# syntax=docker/dockerfile:1

FROM rust:1-slim-trixie AS build
WORKDIR /src
COPY . .
# The caches make rebuilds quick but aren't part of the image, hence the copy.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked && \
    mkdir /out && \
    cp target/release/spork-daemon target/release/spork-server /out/

FROM debian:trixie-slim
# tzdata: Alberta's rules changed in 2026, and stale ones put buses an hour off.
# sqlite3: for backups, see DEPLOY.md.
RUN apt-get update && \
    apt-get install -y --no-install-recommends ca-certificates sqlite3 tzdata && \
    rm -rf /var/lib/apt/lists/* && \
    useradd --uid 10001 --no-create-home --shell /usr/sbin/nologin spork && \
    install -d -o spork -g spork /app/data
COPY --from=build /out/ /usr/local/bin/
WORKDIR /app
COPY spork.toml .
USER spork
VOLUME /app/data
EXPOSE 8080
CMD ["spork-server", "--listen", "0.0.0.0:8080"]
