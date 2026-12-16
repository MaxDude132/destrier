#!/bin/sh
# Builds the example app's image with deploy/Dockerfile and checks it:
# the health check, a request that writes to the database, and a clean stop
# on SIGTERM. Needs Docker. Pass build arguments through, for example
#
#     deploy/test-docker.sh --build-arg DST_VERSION=1.0.1
set -eu

here=$(cd "$(dirname "$0")" && pwd)
image=destrier-deploy-test
name=destrier-deploy-test-$$
port=${PORT:-18000}

docker build -t "$image" -f "$here/Dockerfile" "$@" "$here/example"
trap 'docker rm -f "$name" > /dev/null 2>&1 || true' EXIT
docker run -d --name "$name" -p "127.0.0.1:$port:8000" \
    -e DATABASE_URL=sqlite:/data/notes.db "$image" > /dev/null

fail() {
    echo "test-docker.sh: $*" >&2
    docker logs "$name" >&2 || true
    exit 1
}

# Wait until Docker's own health check passes.
tries=0
until [ "$(docker inspect -f '{{.State.Health.Status}}' "$name")" = healthy ]; do
    tries=$((tries + 1))
    [ $tries -lt 60 ] || fail "the container never became healthy"
    sleep 1
done
echo "healthy"

[ "$(curl -fsS "http://127.0.0.1:$port/health")" = ok ] || fail "/health did not answer ok"
curl -fsS -X POST "http://127.0.0.1:$port/notes" -d '{"text": "hello"}' > /dev/null ||
    fail "POST /notes failed"
curl -fsS "http://127.0.0.1:$port/notes" | grep -q hello || fail "GET /notes did not list the note"
echo "requests answered"

[ "$(docker exec "$name" id -un)" = destrier ] || fail "the server does not run as destrier"

# SIGTERM: the server stops at once (no request is in progress) with code 0,
# long before Docker's 10 seconds are up.
start=$(date +%s)
docker stop "$name" > /dev/null
elapsed=$(($(date +%s) - start))
code=$(docker inspect -f '{{.State.ExitCode}}' "$name")
[ "$code" = 0 ] || fail "the server exited with $code after SIGTERM"
[ $elapsed -lt 5 ] || fail "docker stop took $elapsed seconds"
docker logs "$name" 2>&1 | grep -q "server: stopping" || fail "the server did not log its stop"
echo "stopped cleanly on SIGTERM in ${elapsed}s"
echo "image size: $(docker image inspect -f '{{.Size}}' "$image" | awk '{printf "%.0f MB", $1 / 1000000}')"
