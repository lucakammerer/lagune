# Self-hosting

Lagune is one container with one volume. It listens on port 8000 without TLS. On the computer itself that is enough. For every other computer it needs a proxy with TLS in front of it.

## Start

```sh
docker run -d --name lagune -p 127.0.0.1:8000:8000 \
  -v lagune:/data \
  -e LAGUNE_ACCOUNT=you \
  -e LAGUNE_PASSWORD=your-password \
  ghcr.io/lucakammerer/lagune
```

Then open http://localhost:8000. The first start makes the account. Later starts change neither the account nor its password, whatever the variables say. They do not need them either: whoever may use Docker on this computer can read the variables of a container with `docker inspect`. To get rid of them, remove the container with `docker rm -f lagune` and start it again without the two lines that begin with `-e`.

## With compose

Put [compose.yaml](../compose.yaml) in a folder, and beside it a file `.env`:

```
LAGUNE_ACCOUNT=you
LAGUNE_PASSWORD=your-password
```

```sh
chmod 600 .env
docker compose up -d
```

As soon as you can sign in, delete the line with `LAGUNE_PASSWORD` from `.env` and run `docker compose up -d` again. Then the password is neither in the file nor in the container.

There the container has a read-only file system, no capabilities and at most 512 MB of memory. Container and volume have the same names as above, so every command below works for both.

## Proxy with TLS

The proxy runs on the same computer and passes everything on to `127.0.0.1:8000`. Never publish port 8000 to the network: passwords and files would be readable on the way.

Lagune expects from the proxy:

- the address of the visitor as the last entry of `X-Forwarded-For`. There are ten tries to sign in for each address within ten minutes. With IPv6 a /64 is one address, and a /48 has 40 tries and a /32 160. The passwords of links have ten tries of their own, and the downloads of visitors count by address too.
- `X-Forwarded-Proto` and `Host` as the visitor used them.
- no limit for the size of a request, and none for how long it takes. A file is one request in the browser, and the server may verify a large file for minutes.

### Caddy

Caddy does all of this without further settings, and gets the certificate itself.

```
files.example.com {
	reverse_proxy 127.0.0.1:8000
}
```

### nginx

Without these settings nginx refuses files over 1 MB and gives up after 60 seconds.

```
server {
    listen 443 ssl;
    server_name files.example.com;
    ssl_certificate /etc/ssl/files.example.com.pem;
    ssl_certificate_key /etc/ssl/files.example.com.key;

    client_max_body_size 0;
    location / {
        proxy_pass http://127.0.0.1:8000;
        proxy_http_version 1.1;
        proxy_request_buffering off;
        proxy_read_timeout 1h;
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
    }
}
```

### Traefik

Traefik ends every request whose body takes longer than 60 seconds. At 10 Mbit/s that is a file of about 70 MB. This option allows twelve hours. It belongs to the static configuration and counts for everything behind that entry point, here `https`:

```
--entrypoints.https.transport.respondingTimeouts.readTimeout=12h
```

Not `0`: without any limit strangers could keep connections to the proxy open for ever.

### More than one proxy

If there is another proxy in front, such as Cloudflare, all visitors look like one to Lagune and share their tries to sign in. `LAGUNE_ADDRESS_HEADER` then names the header with the address of the visitor, for example `cf-connecting-ip`. Only set it if nobody can reach Lagune past that proxy, because everybody else can make the header up. Cloudflare also refuses requests over 100 MB in its free plan.

## Computers that sync

See the [README](../README.md#sync-a-folder). The address is then that of the proxy, for example `https://files.example.com`.

## Back up

Everything is in the volume, and the backup is not encrypted: whoever has it can read all files. With `umask 077` only you can read it on this computer. Keep it on a disk that is encrypted, and encrypt it before it goes to a computer of somebody else.

```sh
docker stop lagune
(umask 077 && docker run --rm -v lagune:/data:ro alpine:3.24 tar czf - -C /data . > lagune.new) || rm lagune.new
docker start lagune
names=$(tar tzf lagune.new) && echo "$names" | grep -x ./lagune/accounts.sqlite && mv -f lagune.new lagune.tar.gz
```

The last line has to print `./lagune/accounts.sqlite`. If it does not, the new backup is empty or not complete, for example because the disk is full or there is a typing error in the name of the volume. Then `lagune.tar.gz` is still the one from before.

## Restore

This deletes what is in the volume now, but only if the backup can be read to its end and has an account in it.

```sh
docker stop lagune
docker run --rm -v lagune:/data -v "$PWD":/backup alpine:3.24 sh -c '
  tar tzf /backup/lagune.tar.gz > /tmp/list && grep -qx ./lagune/accounts.sqlite /tmp/list &&
  rm -rf /data/* && tar xzpf /backup/lagune.tar.gz -C /data' &&
docker start lagune
```

If the container does not start again, not all of it was restored. If you can only sign in with the password from the start and there are no files, nothing was. Computers that sync notice that the server is older and send again what it lacks.

Links that you have ended since the backup work again, if their time is not over. Look at the list in the settings of the app and end them once more.

The password and the second factor are those of the backup too. If it is from before you turned the second factor on, it is off now, and nothing says so. So look in the settings of the app, and make new codes for an emergency there, because those that were used since then count again.

## Update

Back up first. With compose:

```sh
docker compose pull
docker compose up -d
```

Without it, remove the container and start it with the command from the top. The files are in the volume and stay.

```sh
docker pull ghcr.io/lucakammerer/lagune
docker rm -f lagune
```

`latest` is the newest state of `main` that passed all checks. Every image also has the first seven characters of its commit as a tag, and a released one its version, for example `0.1.0`. With compose, `LAGUNE_VERSION` in `.env` chooses one. A version may not be able to read what a newer one has written, so to go back, restore the backup from before.

## New password

In the app, or here if you do not know the old one. The command reads the new one from its input, at least 12 characters, and signs out all browsers. Computers that sync stay signed in, unless you add `all` at the end. Links to files and folders go on working until you end them in the settings of the app.

```sh
docker exec -i lagune /lagune-server password /data you
```

A second factor stays on, and the command says so. If the phone and the codes for an emergency are lost, or if somebody else had your password and turned it on, turn it off as well. After that the password is enough again.

```sh
docker exec lagune /lagune-server second-factor-off /data you
```

With a second factor, `lagune login` needs a program that is newer than 0.1.1. An older one only says `http status: 426`. Computers that are signed in already go on with it.

## Sign out

The settings of the app list all browsers and computers that are signed in, each with a button to sign it out. On a computer, `lagune devices` lists them with their numbers, and `lagune sign-out <number>` or `lagune sign-out others` signs them out. Both ask for the password. `lagune sign-out` alone signs out the computer itself. The files on a computer that is signed out stay there.

A browser is signed out after 30 days without use, and 180 days after signing in at the latest. A computer that syncs stays signed in.

## Log

`docker logs lagune` says who signed in, with the address and the name of the device, and who tried to sign in with a wrong password. A wrong one when somebody changes the password or signs out others is not in it. If an account has a second factor, `right password, wrong code` or `right password, one code after too many wrong ones` means that somebody knows the password, also with `in the settings` at the end. If that was not you, change it. The log also says when a second factor was turned on or off. No password is in it, and no name that is not an account, because some type their password there. Of an IPv6 address it has the /64. After 50 wrong passwords within ten minutes for one account the others for it are not listed, and the same goes for wrong codes. The same goes for all names without an account together.

It also says when a link was made or ended, with the account and the number of the link. The number is in the address too, but nobody gets in with it. Neither the secret of the link nor the name of the file is in the log.

## Variables

| Variable | Default | |
|---|---|---|
| `LAGUNE_ACCOUNT` | | Name of the account that the first start makes. Not needed after that |
| `LAGUNE_PASSWORD` | | Its password, at least 12 characters. Not needed after that |
| `LAGUNE_KEEP_FREE_MB` | `1024` | An upload never leaves less than this free on the disk |
| `LAGUNE_ADDRESS_HEADER` | last entry of `X-Forwarded-For` | The header with the address of the visitor, see [More than one proxy](#more-than-one-proxy) |
| `LAGUNE_VERSION` | `latest` | Only in `compose.yaml`: the tag of the image |

`CLOUD_ACCOUNT` and `CLOUD_PASSWORD`, the names from before, still count if the new ones are not set.

Every earlier version stays for ever. To let versions go some days after they were replaced or deleted, give the number of days behind the name of the image, for example `start /data 0.0.0.0:8000 90`. Their space is free 30 days after that.

## Health

`GET /health` answers `ok`, or 503 if the server cannot read its database. Docker asks it too, see `docker ps`.
