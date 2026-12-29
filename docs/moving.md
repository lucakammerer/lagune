# Moving from Nextcloud

Both run side by side for two weeks, and until the last step Nextcloud has everything. So you can go back at any time.

**Never let two programs sync the same folder.** Each takes what the other one downloads for a change by you, and they undo each other's work. Here Nextcloud keeps its folder `~/Nextcloud`, and Lagune gets a copy in `~/Lagune`. The computer needs space for both.

## What Lagune does not have

Look at this first. If you need one of these, keep Nextcloud for it.

- Calendar, contacts, tasks, notes, mail and chat.
- Shares: no links for others, no folder that two accounts have together.
- Apps for phones, so no upload of photos by itself either. A phone can use the app in its browser.
- Programs for macOS and Windows. They are not published yet. In the browser it works there too.
- Editing documents in the browser, together or alone.
- End-to-end encryption.

The files move, and nothing else: no earlier versions, no trash, no comments, tags or favourites. On other computers, the date of a file is that of its download, and who may read or run it is not synced.

Lagune is young. Keep a backup of Nextcloud until long after the move.

## 1. Look

`lagune check` changes nothing and needs no server. Every version after 0.1.1 has it.

```sh
lagune check ~/Nextcloud
```

It says how much there is, and what will not come along: what a `.gitignore` names, the data of Git, symbolic links, and what cannot be read. If you miss something of that on another computer later, this is why. `--all` lists every single file. Commits that you have not pushed are only in the `.git` folder, so push them.

If Nextcloud only shows some of the files here and downloads them when needed, let it download all of them first. What is not here cannot come along.

## 2. Copy

Set up the server as in [self-hosting.md](self-hosting.md), with TLS and a backup every night. Get the program and sign this computer in, see the [README](../README.md#sync-a-folder). Then copy:

```sh
lagune pause
rsync -a --delete --exclude '.sync_*' --exclude '._sync_*' --exclude .nextcloudsync.log --exclude .cloud-unfinished ~/Nextcloud/ ~/Lagune/
lagune resume
```

What it leaves out are the notes of the two programs. Now start `lagune sync ~/Lagune` and let it run. `lagune status` says when everything is on the server.

On every other computer, only sign in and sync an empty folder. Do not copy there: the files come from the server.

## 3. Two weeks side by side

Work in `~/Nextcloud` as before, and nowhere else. Run the copy from above again now and then, always on the same computer and best every evening. It makes `~/Lagune` the same as `~/Nextcloud`, so what you change only in `~/Lagune` is gone after that. The server still has it as an earlier version.

In these weeks, try in Lagune what you do every day: open files on the phone, bring a deleted file back, restore a backup.

## 4. Compare

On a second computer, both folders came from their servers. When neither program has anything left to do, compare them there:

```sh
diff -r --no-dereference -x '.sync_*' -x '._sync_*' -x .nextcloudsync.log -x .cloud-unfinished ~/Nextcloud ~/Lagune
```

This reads every byte. It may only name what `lagune check` has named. With one computer, do that with any other Linux computer that you sign in for an hour.

Also compare the server with itself. This reads all of its files and prints what is damaged, see [Verify](self-hosting.md#verify):

```sh
docker exec lagune /lagune-server verify /data
```

## 5. Switch over

1. Stop working for a moment, and let Nextcloud finish on all computers.
2. End the program of Nextcloud on all of them, and take it out of what starts by itself. Do not delete anything.
3. Copy once more as in step 2, and compare as in step 4.
4. From now on, work only in `~/Lagune`.

Leave the server of Nextcloud and its folders as they are for some more weeks. Nobody writes to them any more. Delete them only when you have restored a backup of Lagune once.

## Going back

**During the two weeks:** Nextcloud has everything. End `lagune sync`, run `lagune sign-out`, and delete `~/Lagune`.

**After the switch:** what is new is only in Lagune. End `lagune sync` on all computers. Then copy on the computer that has made the copies before, and start the program of Nextcloud after that:

```sh
rsync -a --exclude .cloud-unfinished ~/Lagune/ ~/Nextcloud/
```

This deletes nothing, so what you have deleted or renamed since the switch is there again with its old name. Nothing is missing. Earlier versions stay on the server of Lagune, so keep its last backup.
