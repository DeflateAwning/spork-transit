# Deploying with Docker

One image holds both programs. Compose runs them as separate services sharing a
volume, so the web server can be updated without interrupting logging.

You need Docker Engine with Compose v2 on an always-on machine, with about 3 GB
of free memory for loading the largest schedules. The first build
needs a few GB of disk. After that, expect very roughly 100 MB of data per
weekday for each large city; nothing is pruned.

Vancouver, Montréal and Ottawa need [API keys](README.md#api-keys). Copy
`.env.example` to `.env`, fill them in, and run `docker compose up -d` again. Without them, those cities are left out.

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

**Public, at https://sporktransit.mooo.com:** nginx serves the app and certbot
gets a free Let's Encrypt certificate and keeps it renewed.

1. At https://freedns.afraid.org, create the subdomain `sporktransit` under
   `mooo.com`: an `A` record with the host's public IPv4 address. Add an `AAAA`
   record only if IPv6 really reaches the host. If your address changes, set up
   FreeDNS's dynamic update too.
2. Allow ports 80 and 443 in from the internet: the router's port forwarding and
   any cloud firewall. Port 80 must stay open for renewals.
3. Do a trial run, which doesn't count towards Let's Encrypt's limits:

   ```sh
   docker compose --profile https up -d nginx
   docker compose --profile https run --rm --entrypoint certbot certbot certonly \
     --dry-run --non-interactive --agree-tos --register-unsafely-without-email \
     --webroot --webroot-path /var/www/acme --domain sporktransit.mooo.com
   ```

4. If it reports success, start everything:

   ```sh
   docker compose --profile https up -d
   docker compose logs -f certbot
   ```

HTTPS starts working within about 30 seconds of the certificate being issued.
Until then port 443 refuses connections.

Include `--profile https` in later `up` and `down` commands too, or put
`COMPOSE_PROFILES=https` in `.env` once. For another domain, set `SPORK_DOMAIN`
in `.env`.

If certbot fails, it tries again every hour:

* **"too many certificates already issued"**: everyone using a `mooo.com` name
  shares one weekly Let's Encrypt limit. Nothing is wrong; leave it running and
  it should get through. Renewals are much less affected.
* **Timeout or connection refused**: port 80 isn't reachable from the internet,
  or DNS points elsewhere.
* **NXDOMAIN**: the FreeDNS record doesn't exist or hasn't spread yet.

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
docker compose --profile https pull --ignore-buildable   # nginx and certbot, if used
docker compose up -d                                     # with --profile https, if used
docker compose --profile https restart nginx             # if used; loads changes to its config
```

Database changes are applied at startup. They can't be undone, so back up first.
To leave the logger running, update only the web server with
`docker compose up -d --no-deps server`; do this only when the update has no
database changes.

Edits to `spork.toml` need no rebuild: `docker compose restart`.

**Rebuild every month or two even without code changes**, using
`docker compose build --pull --no-cache`, for security updates; plain `build`
reuses the old layers. Time zone rules are compiled into the programs, so `git
pull` first: outdated ones put every bus an hour off.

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
