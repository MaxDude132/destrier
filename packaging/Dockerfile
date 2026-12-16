# syntax=docker/dockerfile:1
#
# The Destrier toolchain image published on Docker Hub as
# maxdude132/destrier: `dst` with the C compiler it links programs with.
#
#     docker run --rm -v "$PWD:/src" maxdude132/destrier run hello.dst
#
# or, in a Dockerfile that builds an app:
#
#     FROM maxdude132/destrier:1.0.1 AS build
#     COPY . /src
#     RUN dst build app.dst
#
# Built for linux/amd64 and linux/arm64 by .github/workflows/publish.yml
# from the repository's root folder (it copies install.sh).

FROM debian:bookworm-slim

# gcc and libc6-dev: dst compiles its runtime and links each program with
# them. curl brings libcurl, which the http module loads at run time, and
# ca-certificates lets it (and Postgres with sslmode) check certificates.
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl gcc libc6-dev \
    && rm -rf /var/lib/apt/lists/*

# A release such as 1.0.0, or nightly. install.sh picks the archive for the
# image's platform and checks it against the release's SHA256SUMS.
ARG DST_VERSION
COPY install.sh /tmp/install.sh
RUN test -n "$DST_VERSION" || { echo "set --build-arg DST_VERSION=1.0.0 (or nightly)" >&2; exit 1; } \
    && sh /tmp/install.sh --version "$DST_VERSION" --dir /usr/local/bin \
    && rm /tmp/install.sh \
    && dst --version

ARG DST_VERSION
LABEL org.opencontainers.image.title="Destrier" \
      org.opencontainers.image.description="The Destrier compiler (dst) with the C compiler it links programs with" \
      org.opencontainers.image.source="https://github.com/MaxDude132/destrier" \
      org.opencontainers.image.documentation="https://maxdude132.github.io/destrier/" \
      org.opencontainers.image.version="${DST_VERSION}"

WORKDIR /src
ENTRYPOINT ["dst"]
CMD ["--help"]
