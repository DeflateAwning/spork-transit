# Deploying with Docker

One image holds both programs. Compose runs them as separate services sharing a
volume, so the web server can be updated without interrupting logging.

You need Docker Engine with Compose v2 on an always-on machine. The first build
needs a few GB of disk. After that, expect very roughly 100 MB of data per
weekday; nothing is pruned.

## Start

```sh
git clone https://github.com/DeflateAwning/spork-transit.git
cd spork-transit
docker compose up -d --build
docker compose ps          # both should become "healthy" within about 2 minutes
```

The app is now at http://127.0.0.1:8080, on that machine only. Use
`SPORK_PORT=9000` in a `.env` file to change the port.

## Reach it from your phone

Location ("Near me") needs HTTPS. The app has **no login**: anyone who can open
it can use it.

**Only you, with Tailscale** (recommended): on the host, run
`tailscale serve --bg 8080`. It prints the HTTPS address.

**Public, with your own domain:** point the domain's DNS at the host, open ports
80 and 443, then:

```sh
echo 'SPORK_DOMAIN=transit.example.com' >> .env
docker compose --profile https up -d
```

Caddy obtains and renews the certificate. Include `--profile https` in later
`up` and `down` commands too.

## Bring existing data

To keep history logged outside Docker, copy it in **before the first start**.
Stop the old daemon first, then:

```sh
docker compose build
docker compose run --rm --no-deps --user root --cap-add CHOWN --cap-add DAC_OVERRIDE \
  -v "$PWD/data:/from:ro" daemon \
  sh -c 'cp -r /from/. data/ && chown -R spork:spork data'
docker compose up -d
```

## Update

```sh
git pull
docker compose build --pull
docker compose up -d
```

Database changes are applied at startup. They can't be undone, so back up first.
To leave the logger running, update only the web server with
`docker compose up -d --no-deps server`; do this only when the update has no
database changes.

Edits to `spork.toml` need no rebuild: `docker compose restart`.

**Rebuild every month or two even without code changes**, using
`docker compose build --pull --no-cache`. Time zone rules are fixed when the
image is built, and outdated ones put every bus an hour off. Plain `build`
reuses the old layer.

## Back up

The database is in use, so don't copy the file directly. This makes a
consistent copy while everything runs (it needs free space for a second copy):

```sh
docker compose exec daemon sqlite3 data/spork.db ".timeout 20000" ".backup data/backup.db"
docker compose cp daemon:/app/data/backup.db "./spork-$(date +%F).db"
docker compose exec daemon rm data/backup.db
```

`data/gtfs` holds the original schedule files. They're already loaded in the
database, so backing them up is optional.

To restore, replacing the current database:

```sh
docker compose down
docker compose run --rm --no-deps --user root --cap-add CHOWN --cap-add DAC_OVERRIDE \
  -v "$PWD/spork-2027-01-31.db:/restore.db:ro" daemon \
  sh -c 'rm -f data/spork.db-wal data/spork.db-shm && cp /restore.db data/spork.db && chown spork:spork data/spork.db'
docker compose up -d
```

## Check on it

```sh
docker compose logs -f daemon
docker system df -v | grep spork     # volume size
```

* **`daemon` unhealthy:** it hasn't polled for over 3 minutes. Docker doesn't
  restart unhealthy containers by itself, so look at the logs. An outage at the
  agency does not make it unhealthy; the app's feed page shows those.
* **"No schedule yet":** the first schedule is still loading, or its download
  failed. See the daemon's logs.
* **"feed file was cut short"** is normal for Calgary and handled.

`docker compose down` stops everything and keeps the data. Adding `-v`
**deletes all recorded history**.

## Storage

Keep the volume on a local disk. SQLite's write-ahead log needs shared memory,
so NFS or SMB can corrupt the database. On Docker Desktop, keep the named volume
rather than switching to a bind mount.
