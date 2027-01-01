# Deploying a web app

A Destrier program compiles to one native executable. A web app built with the [server module](library/server.md) is deployed like any other compiled server: copy the executable to a machine (or into a container image), give it its settings through environment variables, and run it under something that restarts it and stops it with SIGTERM. The executable links only to the C library, so the machine needs neither `dst` nor a C compiler.

This page goes through what a production app should do, then a [Dockerfile](#docker), [HTTPS](#https), [reverse proxies](#behind-a-reverse-proxy), [shutting down](#shutting-down), [migrations](#database-migrations) and [running without containers](#without-containers). [deploy/example/app.dst](../deploy/example/app.dst) is a small app that does all of it.

## A production-ready app

Three things make an app easy to deploy: it reads its settings from the environment, it binds to the address it is told, and it has a health check.

```destrier check
from server import Server, Tls
from sql import connect
from system import environment

database Notes on connect(environment("DATABASE_URL") ?? "sqlite:notes.db") {
    migrate on open
    table Note {
        text: String
    }
}

app = Server(title = "Notes", docs = environment("API_DOCS") ?? "on" != "off")

class Unavailable {
    message: String

    fun status() -> Int {
        503
    }
}

@app.get("/health")
fun health() -> String ! Unavailable {
    match Note.count() {
        Failure(error) => fail Unavailable("database: {error.message}")
        _ => "ok"
    }
}

port = (environment("PORT") ?? "8000").to_int() ?? 8000
host = environment("HOST") ?? "127.0.0.1"
cert = environment("TLS_CERT")
tls = cert ? Tls(cert, environment("TLS_KEY") ?? "key.pem") : none
app.serve(port = port, host = host, tls = tls)!
```

**Settings.** [`environment(name)`](library/system.md) reads a variable, or `none` when it is not set, so `??` gives the default used on a developer's machine. Keep passwords and keys out of the source: a Postgres URL with its password, an API token, the TLS key's path all come from the environment. The variables this page uses:

| Variable | Read by | Example |
| --- | --- | --- |
| `PORT` | the app | `8000` |
| `HOST` | the app | `0.0.0.0` in a container, `127.0.0.1` behind a proxy on the same machine |
| `DATABASE_URL` | the app, for [`connect`](library/sql.md#declaring-a-database) | `postgres://notes:secret@db:5432/notes`, `sqlite:/data/notes.db` |
| `TLS_CERT`, `TLS_KEY` | the app, for [HTTPS](#https) | `/run/secrets/cert.pem` |
| `API_DOCS` | the app | `off` to hide `/docs` and `/openapi.json` |
| `PGUSER`, `PGPASSWORD`, ... | `postgres(...)` itself, for the parts the URL leaves out | |

The names are the app's own choice: the server reads no variable by itself.

**Host.** `serve` listens on `127.0.0.1` unless told otherwise, which only the same machine can reach. That is the right default on a laptop and behind a reverse proxy on the same machine; in a container, or when clients connect directly, listen on `0.0.0.0`. The [Dockerfile](#docker) sets `HOST=0.0.0.0`.

**Health check.** A route that answers 200 when the app can do its work, and something else when it cannot, lets a load balancer, Docker or Kubernetes take a broken instance out of rotation and restart it. Checking the database, as above, catches a lost connection; keep the check cheap, since it runs every few seconds. Since every request is logged, a health check every 30 seconds adds a log line every 30 seconds.

`app.test` checks the route without a network:

```destrier
from server import Server
from sql import connect
from http import Request

database Notes on connect("sqlite::memory:") {
    table Note {
        text: String
    }
}

app = Server()

class Unavailable {
    message: String

    fun status() -> Int {
        503
    }
}

@app.get("/health")
fun health() -> String ! Unavailable {
    match Note.count() {
        Failure(error) => fail Unavailable("database: {error.message}")
        _ => "ok"
    }
}

response = app.test(Request.get("/health"))
print("{response.status} {response.text()!}")
```

```text output
200 ok
```

**Logs.** The server's `logger` writes one line per request, and the program's own [loggers](library/log.md) their lines, to standard output by default, beside what the program prints. Away from a terminal (in Docker, under systemd) each is one JSON object per line, which log collectors read field by field; `DESTRIER_LOG_LEVEL=debug` or `DESTRIER_LOG_FORMAT=text` change every logger that does not set its own level or format. The lines saying where the server listens and when it stops go to standard error. Nothing is written to files unless a logger's `output` is a file.

## Docker

[deploy/Dockerfile](../deploy/Dockerfile) builds an app in two stages. The first has `dst` and a C compiler, which `dst` uses to link programs, and compiles the app; the second is `debian:bookworm-slim` with the compiled program alone, about 90 MB. Copy `deploy/Dockerfile` next to your app's entry file, with [deploy/example/.dockerignore](../deploy/example/.dockerignore), then:

```sh
docker build -t notes .
docker run --rm -p 8000:8000 -v notes-data:/data -e DATABASE_URL=sqlite:/data/notes.db notes
```

What the Dockerfile does, and the arguments it takes:

- `--build-arg APP=src/main.dst` names the entry file (default `app.dst`). The files it imports, and its `migrations/` folders, are compiled into the program: the image holds no source.
- `--build-arg DST_VERSION=1.6.4` installs that release of `dst` with [install.sh](../install.sh): the file names one, so that a build can be repeated, and is changed to move to a newer one. `nightly` is the newest build of `main`.
- The runtime stage installs `curl`, for the health check, and `ca-certificates`. `curl` brings `libcurl`, which programs using the [http module](library/http.md) load when they run.
- The program runs as the user `destrier`, in `/app`. `/data` is a volume, owned by that user, for an SQLite database; a Postgres app does not need it.
- Uploaded files (`upload.store`, the admin's file and picture columns) go to the media folder, which a fresh deploy loses unless it is on a volume. On platforms without volumes, or with several instances, keep them in a bucket with `Server(media = Bucket.from_environment() ?? Folder("media"))` ([files in a bucket](library/server.md#files-in-a-bucket)).
- `HOST=0.0.0.0` and `PORT=8000` are set, and port 8000 is exposed.
- `HEALTHCHECK` asks `http://127.0.0.1:$PORT/health` every 30 seconds, so `docker ps` shows the container as `healthy` or `unhealthy`. Change the path if your health check is elsewhere, or delete the line if there is none.
- The program is started in the exec form, as process 1, so `docker stop` sends SIGTERM to the server itself (see [Shutting down](#shutting-down)).
- Folders the app serves as files (`Server(files = Map("/assets" -> "public"))`) are read when the app runs, from its working directory: uncomment the `COPY` line for them in the runtime stage.

Instead of installing `dst` itself, the build stage can start `FROM maxdude132/destrier:1 AS build`, the [Docker Hub image](getting-started/installing.md#with-docker) that already has `dst` and `gcc`; then drop its `apt-get` and `install.sh` lines and the `DST_VERSION` argument.

The images are built for the machine that builds them; `docker buildx build --platform linux/amd64,linux/arm64` builds both kinds of Linux, since `dst` has a release for each.

[deploy/compose.yaml](../deploy/compose.yaml) runs the example app with Postgres:

```sh
cd deploy
docker compose up --build
curl -X POST localhost:8000/notes -d '{"text": "hello"}'
```

**Postgres settings.** `atomic` blocks and handlers that write run `SERIALIZABLE`, and Postgres keeps a record of what each one read (predicate locks) until the transactions that overlapped it end, in a table of fixed size: `max_pred_locks_per_transaction` (64 by default) times `max_connections`. Handlers that only read take none, so a stock Postgres serves any number of concurrent reads. A write-heavy app with many connections can still fill it; a block that does is run again, but if `out of shared memory` shows up often in the logs, raise the setting (`ALTER SYSTEM SET max_pred_locks_per_transaction = 256`, then restart Postgres; managed services such as Railway take it as a server setting).

## HTTPS

There are two ways to serve HTTPS, and both are fine.

**The built-in TLS.** `app.serve(tls = Tls("cert.pem", "key.pem"))` serves HTTPS itself (Mbed TLS, TLS 1.2 and 1.3), from a PEM certificate chain (the certificate first, then the intermediates) and a PEM private key. With the app above:

```sh
TLS_CERT=/etc/notes/fullchain.pem TLS_KEY=/etc/notes/privkey.pem PORT=443 HOST=0.0.0.0 ./notes
```

The files are read once, when `serve` starts, so a renewed certificate (Let's Encrypt renews every 60 to 90 days) is used after a restart: have the renewal restart the app, for example with certbot's `--deploy-hook "systemctl restart notes"`. The server does not answer plain HTTP on another port; a client that types `http://` gets no answer. Listening on port 443 needs root, or the capability to bind low ports (`AmbientCapabilities=CAP_NET_BIND_SERVICE` in a systemd unit), or a container that maps 443 to the app's port.

In a container, mount the files rather than building them into the image: `-v /etc/letsencrypt:/etc/letsencrypt:ro -e TLS_CERT=... -e TLS_KEY=...`, or Docker and Kubernetes secrets.

**A reverse proxy in front.** A proxy such as Caddy, nginx or a cloud load balancer holds the certificate, renews it, redirects `http://` to `https://`, and passes plain HTTP to the app. This is the usual choice when several apps share a machine, or when a platform (Fly.io, Railway, Cloud Run, Kubernetes ingress) already terminates TLS. The app then listens on plain HTTP.

## Behind a reverse proxy

The app speaks HTTP/1.1 with keep-alive, which every proxy speaks to its upstreams. With Caddy, which also gets and renews the certificate:

```text
notes.example.com {
    reverse_proxy 127.0.0.1:8000
}
```

With nginx:

```nginx
upstream notes {
    server 127.0.0.1:8000;
    keepalive 16;
}

server {
    listen 443 ssl;
    server_name notes.example.com;
    ssl_certificate     /etc/letsencrypt/live/notes.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/notes.example.com/privkey.pem;
    client_max_body_size 32m;              # the server's own limit

    location / {
        proxy_pass http://notes;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
        # Websockets:
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection $connection_upgrade;
        proxy_read_timeout 1h;
        # Streamed answers (Generator<String>) go out as they are made:
        proxy_buffering off;
    }
}

map $http_upgrade $connection_upgrade {
    default upgrade;
    ''      '';
}
```

Things to know:

- **Listen on `127.0.0.1`** when the proxy is on the same machine, so the app cannot be reached around it.
- **Client addresses.** Say how many proxies stand before the app: `Server(trusted_proxies = 1)` behind one, as on Fly.io or with the nginx above; 2 with a CDN before that proxy, and 2 on Railway, whose own edge counts for two (seen in December 2026; Railway does not promise the number). To check the number, ask the app for a page from an address you know, and compare it with `client` in the request log: the address of a proxy means one too few. `request.client` is then the address the farthest of them was called from, read from `X-Forwarded-For`, and the scheme the one it was called with, from `X-Forwarded-Proto`. The request log, `rate_limit`, `Limit`, the session cookie's `Secure` and `strict-transport-security` follow. Without the setting those headers count for nothing, since any client can send them: every visitor then has the proxy's address, and shares one rate limit. Count only proxies that every request passes through, or a client could choose its address.
- **Websockets** need the `Upgrade` and `Connection` headers passed on (Caddy does this by itself) and a read timeout longer than the quietest connection.
- **Streamed answers** reach the client chunk by chunk only if the proxy does not buffer them: `proxy_buffering off` in nginx, `flush_interval -1` in Caddy's `reverse_proxy`.
- **Request bodies** are limited to 32 MB by the server; a proxy's own limit (nginx allows 1 MB by default) may be lower.

## Shutting down

On SIGTERM or SIGINT, `serve` stops accepting connections, lets the requests already started finish for up to 10 seconds, closes websockets, and returns; the statements after `serve` then run, and the program exits. A request in progress is not cut off by a deploy, and a handler is never stopped halfway (handlers are [atomic](library/server.md#handlers-are-atomic) anyway).

So the program must receive the signal, and be given more than 10 seconds before it is killed:

- **Docker** sends SIGTERM to process 1 and kills it 10 seconds later. The Dockerfile's exec-form `CMD` makes the server process 1; a shell-form `CMD`, or a script that does not `exec` the server, would get the signal instead and the server would be killed without finishing. Give a little margin with `docker stop --time 15`, or `stop_grace_period: 15s` in Compose (as in [compose.yaml](../deploy/compose.yaml)).
- **Kubernetes** sends SIGTERM and waits `terminationGracePeriodSeconds` (30 by default). Since a load balancer may still send requests for a moment after a pod is told to stop, a short `preStop` sleep keeps them from being refused:

  ```yaml
  containers:
    - name: notes
      image: notes:1.0
      ports: [{containerPort: 8000}]
      env:
        - {name: DATABASE_URL, valueFrom: {secretKeyRef: {name: notes, key: database-url}}}
      readinessProbe: {httpGet: {path: /health, port: 8000}, periodSeconds: 5}
      livenessProbe: {httpGet: {path: /health, port: 8000}, periodSeconds: 30, failureThreshold: 3}
      lifecycle: {preStop: {exec: {command: ["sleep", "5"]}}}
  ```

- **systemd** sends SIGTERM and waits 90 seconds by default (see [below](#without-containers)).

## Database migrations

A deploy that changes a database's schema brings [migrations](library/sql.md#migrations) with it, and they must run before the new code uses the database. Migrations are compiled into the program, so the image needs no migration files. There are two ways to run them.

**`migrate on open`** in the `database` block makes the program apply its pending migrations itself, before its first statement runs, so a new version migrates as it starts. Nothing else is needed, which suits a single instance and SQLite. With several instances on Postgres, a lock makes the instances that start together take turns, and each later one finds nothing left to do. While a migration runs, the new instance is not yet listening, so its health check fails until it is done; give a long migration a long `start-period`.

**`dst migrate`** as a step of the deploy, before the new version starts, keeps migrations out of the app's start, so a failed migration stops the deploy instead of an instance. It needs `dst` and a C compiler, which the build stage of the Dockerfile has:

```sh
docker build --target build -t notes-build .
docker run --rm -e DATABASE_URL=postgres://... notes-build dst migrate app.dst
```

Run it as a release step of your platform (a Kubernetes Job, a CI step before the rollout, Fly's `release_command`), with the same `DATABASE_URL` as the app.

Either way, the old version keeps running while the migration runs, and until the new version replaces it, so each migration must leave a schema the old version still works with. `dst migrations make` [splits a change](library/sql.md#migrations) that would break it into expand, backfill and contract steps: deploy them one release at a time. A program that starts against a database with a migration it does not know refuses to use it, so rolling back to an older version after a migration does not write to a schema it does not expect; a mistake is fixed by a new migration, not by undoing one.

## The first admin account

An app with an [admin](library/admin.md) adds its accounts itself, so the running image needs nothing more: the program takes `admin user add`, reads the password from `DESTRIER_ADMIN_PASSWORD` (or asks for it twice on a terminal) and adds the account to the database it uses, without starting the server:

```sh
docker run --rm -it -v notes-data:/data -e DATABASE_URL=sqlite:/data/notes.db notes /app/server admin user add max
```

## Without containers

Build the program where `dst` is installed, for the machine it will run on (the same processor, and a C library at least as new; a program built on Ubuntu 22.04 runs on any newer Linux):

```sh
dst build app.dst            # writes ./app
scp app notes.example.com:/opt/notes/notes
```

and run it with systemd, which restarts it when it stops and sends its output to the journal (`journalctl -u notes`):

```ini
# /etc/systemd/system/notes.service
[Unit]
Description=Notes
After=network-online.target
Wants=network-online.target

[Service]
ExecStart=/opt/notes/notes
WorkingDirectory=/var/lib/notes
StateDirectory=notes
DynamicUser=yes
Environment=HOST=127.0.0.1 PORT=8000 DATABASE_URL=sqlite:/var/lib/notes/notes.db
# Secrets in a file only root can read: DATABASE_URL=postgres://...
EnvironmentFile=-/etc/notes/env
Restart=on-failure
TimeoutStopSec=15

[Install]
WantedBy=multi-user.target
```

```sh
sudo systemctl daemon-reload
sudo systemctl enable --now notes
```

A new version is the new executable copied over the old one, then `sudo systemctl restart notes`: the old process finishes its requests, then the new one starts. For a deploy with no moment where the port is closed, run two instances behind the proxy and restart them one at a time.

## Checklist

- Settings, secrets and the database URL come from environment variables.
- The app listens on `0.0.0.0` in a container, `127.0.0.1` behind a proxy on the same machine.
- `/health` answers 200 when the app works, and the platform checks it.
- `trusted_proxies` says how many proxies stand before the app, if any.
- HTTPS is served by the app (`Tls(...)`, restarted when the certificate is renewed) or by a proxy in front.
- The server is process 1 in its container (exec-form `CMD`), with more than 10 seconds to stop.
- Migrations run with `migrate on open` or a `dst migrate` step before the new version starts.
- `API_DOCS=off`, or `Server(docs = false)`, if the API's documentation should not be public.
- Memory: the program runs one thread per core it may use (its container's CPU limit counts on Linux), and each thread keeps some memory of its own. On a plan with many cores and little traffic, `DESTRIER_THREADS=2` (or 4) keeps the server small; a page's renderers (`frontend = ...`) are at most 4 programs of one thread each, `DESTRIER_PAGE_RENDERERS` and `DESTRIER_PAGE_THREADS` change that.
