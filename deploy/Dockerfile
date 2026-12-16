# syntax=docker/dockerfile:1
#
# Builds a Destrier web app into a small image. Copy this file (and
# example/.dockerignore) next to your app's entry file, then:
#
#     docker build -t myapp .
#     docker run -p 8000:8000 myapp
#
# See docs/deployment.md for the settings the app should read, health
# checks, HTTPS, migrations and running behind a reverse proxy.

# ---- Build stage: dst and a C compiler, which dst uses to link programs.
FROM debian:bookworm-slim AS build

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl gcc git libc6-dev \
    && rm -rf /var/lib/apt/lists/*

# Which dst to install: a release such as 0.2.0, or nightly (the newest
# build of main). Pin a release for builds you can repeat.
ARG DST_VERSION=nightly
RUN curl -fsSL https://raw.githubusercontent.com/MaxDude132/destrier/main/install.sh \
    | sh -s -- --version "$DST_VERSION" --dir /usr/local/bin

WORKDIR /src
COPY . .

# The program's entry file. Its migrations (migrations/<Database>/) are
# compiled into the program, so the image does not need them.
ARG APP=app.dst
RUN dst build "$APP" && mv "$(basename "$APP" .dst)" /server

# ---- Runtime stage: the compiled program and what it may load at run time.
FROM debian:bookworm-slim

# Programs link only to libc and libm. libcurl is loaded by the http module
# (and curl runs the health check); ca-certificates lets both, and Postgres
# connections with sslmode, check certificates.
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --create-home --home-dir /app destrier \
    && mkdir /data && chown destrier /data

COPY --from=build /server /app/server
# Folders the app serves with Server(files = ...), read at run time:
# COPY --from=build /src/public /app/public

USER destrier
WORKDIR /app
# /data is the place for an SQLite database: mount a volume there.
VOLUME /data

ENV HOST=0.0.0.0 PORT=8000
EXPOSE 8000

# Expects a route answering 200 at /health (see docs/deployment.md).
HEALTHCHECK --interval=30s --timeout=3s --start-period=10s --retries=3 \
    CMD curl -fsS "http://127.0.0.1:${PORT}/health" > /dev/null || exit 1

# The exec form makes the server process 1, so `docker stop` sends SIGTERM to
# it: the server stops accepting connections and finishes the requests
# already started (up to 10 seconds) before it exits.
CMD ["/app/server"]
