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

Load everything onto this computer first. What is not here cannot come along, and the program of Nextcloud does not always say that something is missing:

- In its settings, choose all folders. Those that somebody has deselected are only on the server, and so are large ones, if it asked before loading them and nobody answered.
- If it only shows files and loads them when needed, tell it to keep all of them on this computer.

`lagune check` changes nothing and needs no server. Every version after 0.1.1 has it.

```sh
lagune check ~/Nextcloud
```

It says how much there is, and what will not come along: what a `.gitignore` names, the data of Git, symbolic links, and what cannot be read. If you miss something of that on another computer later, this is why. It also names files like `film.mp4.nextcloud`, which only stand for one on the server. `--all` lists every single file. Commits that you have not pushed are only in the `.git` folder, so push them.

Then ask the server of Nextcloud itself, with [rclone](https://rclone.org/install/). The address is in the settings of its Files app under WebDAV, and an app password is made in the settings under Security. Delete that password when you have moved.

```sh
rclone config create nextcloud webdav vendor=nextcloud url=https://cloud.example.com/remote.php/dav/files/you user=you pass=app-password
rclone check nextcloud: ~/Nextcloud --one-way --size-only
```

This changes nothing. It compares the name and size of every file on the server with this computer, and names what is not here. Go on when it says `0 differences found`.

## 2. Copy

Set up the server as in [self-hosting.md](self-hosting.md), with TLS and a backup every night. Get the program and sign this computer in, see the [README](../README.md#sync-a-folder). Then copy:

```sh
lagune pause
rsync -a --update --backup --backup-dir="$HOME/Lagune-replaced/$(date +%F-%H%M%S)" --exclude '.sync_*.db*' --exclude '._sync_*.db*' --exclude .nextcloudsync.log --exclude .cloud-unfinished ~/Nextcloud/ ~/Lagune/
lagune resume
```

What it leaves out are the notes of the two programs. `rsync` says nothing if all went well. If it says something, not everything was copied, although the last line still runs. Step 4 names the usual reason.

Now start `lagune sync ~/Lagune` and let it run. `lagune status` says when everything is on the server.

On every other computer, only sign in and sync an empty folder. Do not copy there: the files come from the server.

## 3. Two weeks side by side

Work in `~/Nextcloud` as before, and nowhere else. Run the copy from above again now and then, always on the same computer and best every evening. It only adds what is new or newer, and leaves a file alone that is newer in `~/Lagune`. What you delete or rename in Nextcloud stays in `~/Lagune` under its old name until step 5.

Whatever a copy replaces in `~/Lagune` goes to `~/Lagune-replaced`, into a folder with the time of the copy. Mostly that is the version from before of a file that you have changed in Nextcloud. But if Nextcloud has a folder or a symbolic link where `~/Lagune` has a file, that file goes there too, even if it is newer. This folder is outside of `~/Lagune`, so it is not synced and only this computer has it. Look through it before you delete it.

In these weeks, try in Lagune what you do every day: open files on the phone, bring a deleted file back, restore a backup.

## 4. Compare

On a second computer, both folders came from their servers. When neither program has anything left to do, compare them there:

```sh
diff -r --no-dereference -x '.sync_*.db*' -x '._sync_*.db*' -x .nextcloudsync.log -x .cloud-unfinished ~/Nextcloud ~/Lagune
```

This reads every byte. What it can name:

- **Only in Nextcloud:** what `lagune check` has named. Anything else is missing.
- **Only in Lagune:** what you have deleted or renamed in Nextcloud since the first copy, or what the program of Nextcloud itself leaves out.
- **Files that differ:** the date of the one in `~/Lagune` was newer. Look at both and keep the right one.
- **`is a regular file while file ... is a directory`:** a folder in Nextcloud has become a file. `rsync` does not replace the folder in `~/Lagune`, and says `could not make way for new regular file` with every copy. Give the folder in `~/Lagune` another name and copy once more.

With one computer, do that with any other Linux computer that you sign in for an hour.

Also compare the server with itself. This reads all of its files and prints what is damaged, see [Verify](self-hosting.md#verify):

```sh
docker exec lagune /lagune-server verify /data
```

## 5. Switch over

1. Stop working for a moment, and let Nextcloud finish on all computers.
2. End the program of Nextcloud on all of them, and take it out of what starts by itself. Do not delete anything.
3. Copy once more as in step 2, and compare as in step 4. Delete in `~/Lagune` what you had deleted in Nextcloud.
4. Run `rclone check` from step 1 again with `~/Lagune` instead of `~/Nextcloud`. It asks the server of Nextcloud once more. `file not in` must not come up, because then something is missing in `~/Lagune`. `sizes differ` may only name files of which you have kept the one from Lagune. What you have deleted in both is not named.
5. Give the old folder another name. Then a copy that somebody starts out of habit, or that runs by itself, finds nothing and changes nothing:

```sh
mv -T ~/Nextcloud ~/Nextcloud-old
```

From now on, work only in `~/Lagune`.

Leave the server of Nextcloud and `~/Nextcloud-old` as they are. Nobody writes to them any more, and they are your way back. Whether they ever go is up to you. Before that, all of this has to be certain:

- Step 4 of the switch has found nothing missing, and it asked the server, not only a computer. The same goes for everybody else who has an account there.
- What Lagune does not have is somewhere else: calendars, contacts, earlier versions, the trash.
- You have restored a backup of Lagune once, and found your files in it.
- There is a verified backup of Lagune on another disk.

## Going back

**During the two weeks:** Nextcloud has everything. End `lagune sync`, run `lagune sign-out`, and delete `~/Lagune`.

**After the switch:** what is new is only in Lagune. End `lagune sync` on all computers when `lagune status` has nothing left to say there. Then copy on the computer that has made the copies before:

```sh
mv -T ~/Nextcloud-old ~/Nextcloud &&
rsync -a --backup --backup-dir="$HOME/Nextcloud-replaced/$(date +%F-%H%M%S)" --exclude .cloud-unfinished ~/Lagune/ ~/Nextcloud/
```

Start the program of Nextcloud only if `rsync` has said nothing. If a folder has become a file since, it cannot replace that folder and says so. Then give the folder in `~/Nextcloud` another name, and run the second line again.

What you have deleted or renamed since the switch is there again with its old name. Whatever `rsync` replaces in `~/Nextcloud` goes to `~/Nextcloud-replaced`: the version from before of every file that you have changed, and a file whose name is that of a folder by now. What a `.gitignore` names was never synced, so what another computer has of that since the switch is only there. Earlier versions stay on the server of Lagune, so keep its last backup.
