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

This copies all accounts with every version that the server still has into the folder `lagune-backup`, while the server runs and devices sync. The next time it only takes what is new, so it can run every night. The folder is a whole backup at any time, also if the computer is switched off in the middle.

```sh
mkdir -p -m 700 lagune-backup
docker run --rm --user 0 -v lagune:/data -v "$PWD/lagune-backup":/backup \
  ghcr.io/lucakammerer/lagune backup /data /backup
```

If it fails, it says why, and what was there before is still good. For example, it refuses if the server has less than the backup, because then the backup is what you need. After you have restored an older one on purpose, choose a new folder.

The backup is the server as it was then. If you let old versions go after some days, they are not in the next backup either. Whoever wants to go further back needs more than one. Run this after a backup, at most once a day. It keeps what is there now under its date and takes almost no space, because both have the same files on the disk:

```sh
sudo cp -alT lagune-backup "lagune-backup-$(date +%F)"
```

To restore such a day, put its folder into the commands below. Delete a day whenever you like. `lagune-backup` itself never gets smaller. When it is too large, begin a new folder, and delete the old one when the new one is verified.

A backup on the same disk does not help if the disk breaks. It is also not encrypted: whoever has it can read all files. Only root can read this folder. Keep it on a disk that is encrypted, and encrypt it before it goes to a computer of somebody else. If another program copies it from here, not while a backup runs, and verify the copy each time: a file of which only half arrived is never copied again. Never start a server on the backup itself: it would write into it, and also into the one of the same day from the command above, because both have the same files. Copy it first, with `cp -a` and without `l`.

## Verify

This reads every byte and names every file and version that is not whole any more. It changes none of them. Do it now and then, because nobody notices a broken disk otherwise.

```sh
docker run --rm --user 0 -v "$PWD/lagune-backup":/backup:ro ghcr.io/lucakammerer/lagune verify /backup
```

The same for the server itself, which goes on meanwhile:

```sh
docker exec lagune /lagune-server verify /data
```

If something is damaged on the server, back up once more into the same folder first. That takes what is new and keeps what is whole there, even if it says in the end that something was not whole. If it refuses, the last backup is what you have. Verify the backup, and restore it.

If something is damaged in the backup, back up and verify once more. If it still is, begin a new folder. Delete the old one only when the new one is verified.

## Restore

This deletes what is in the volume now, but only if there is a backup with accounts in the folder. Verify it before.

```sh
docker stop lagune
docker run --rm -v lagune:/data -v "$PWD/lagune-backup":/backup:ro alpine:3.24 sh -c '
  test -s /backup/*/accounts.sqlite && rm -rf /data/* && cp -a /backup/* /data &&
  chown -R 65532:65532 /data' &&
docker start lagune
```

If the container does not start again, not all of it was restored. If you can only sign in with the password from the start and there are no files, nothing was. Computers that sync notice that the server is older and send again what it lacks. What somebody only had in the browser since the backup is lost.

Who may sign in is as old as the backup too. So do this right after it, if it has happened since:

- **The password was changed:** the old one is good again, and the new one is not. Set it once more with `docker exec -i lagune /lagune-server password /data you`.
- **A computer or browser was signed out:** it gets in again. `lagune devices` lists them, and `lagune sign-out <number>` signs it out once more. The app can do both too.
- **A computer was signed in:** the server does not know it. Run `lagune sign-out` and `lagune login` there, and sync a new, empty folder. In the old one, every file would be there twice after that. What is only in the old one, copy over by hand.
- **A link was ended:** it works again if its time is not over. End it once more in the settings of the app.
- **The second factor was turned on:** it is off again, and nothing says so. Turn it on in the settings of the app. If it was on before the backup, make new codes for an emergency there, because those that were used since then count again.
- **An account was made:** it is gone with its files, unless they are on a computer.

A backup from before `lagune-backup`, which is a file `lagune.tar.gz`, comes back like this:

```sh
docker stop lagune
docker run --rm -v lagune:/data -v "$PWD":/backup alpine:3.24 sh -c '
  tar tzf /backup/lagune.tar.gz > /tmp/list && grep -qx ./lagune/accounts.sqlite /tmp/list &&
  rm -rf /data/* && tar xzpf /backup/lagune.tar.gz -C /data' &&
docker start lagune
```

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
