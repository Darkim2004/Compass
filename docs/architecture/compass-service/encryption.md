# `compass-service`: encrypted folders on Linux

`walk/linux/encryption.rs` in `compass-windows` and `scanner/encrypted.rs`
(issue #270). ext4 and a few other file systems can encrypt a folder on their own
(fscrypt), usually someone's home. Without its key such a folder still opens and
lists, but under encoded names such as `2jX36LhPnkn-T6uVSY4yD9yLsp6aQ4KP`. A login
adds the key, a logout may take it away, and neither is an event.

So what is in a locked folder is not indexed, and the folder itself is: its own name
is not encrypted. Its files are found within seconds of unlocking it, and leave the
results within seconds of locking it (user decision 2026-12-25): they cannot be
opened, and a restart would forget them anyway, since the index of a Linux disk is
never stored.

## What the kernel tells

- `statx`, which the walk calls for each entry, says whether it is encrypted. A disk
  without encrypted folders pays for a look at that bit, one more call for each walk and
  each changed folder, and, with inotify, one for each folder that gets a watch.
- `FS_IOC_GET_ENCRYPTION_POLICY_EX` on the folder gives the ID of its key.
- `FS_IOC_GET_ENCRYPTION_KEY_STATUS` on any folder of that file system says whether a
  key is there. Any account may ask, and it takes about 0.5 µs.

**"Partly removed" counts as locked.** That is what a folder is when a program had a
file open while it was locked, until it is locked again without one. Its own names
still read as they are, but the folders in it already list encoded ones.

**Only the topmost encrypted folder counts.** A folder is empty when it is encrypted,
and below it the kernel accepts neither another policy nor a folder from outside.

**Version 1 policies are left alone**, and walked like any folder. Their key can be in
a keyring of its account, where the status is always "absent": a service would see
real names only in the folders that the account has just opened, and a host in that
account's own terminal sees them all. `fscrypt` makes version 2 policies when it is set
up on Linux 5.4 or later.

## How it is followed

A walk returns the encrypted folders it met (`ScanResult::encrypted`), each with its
key and whether it was unlocked, and does not list the locked ones.
`EncryptedFolders` keeps them for each unit, as they were when they were read. What is
read again replaces what was known at or below it, so a folder renamed or removed is
known no longer. They belong to a unit because another disk can be mounted inside an
encrypted home, and stay readable when the home is locked.

`Scanner::follow_locks` asks for each key in the 5 s round, after the
[mount table](mounts.md) and before the changes of the watches are taken, and again after
each batch of changes was read (issue #276). Where the answer is another one now:

- **On a disk followed whole** that folder alone is read again. One found locked loses
  every row below it (`take_walk`).
- **With inotify** the root is watched anew and its unit scanned. The old watch has none
  on what was locked, or holds folders that are being locked: the kernel does not finish
  locking what is watched. A locked folder gets no watch (`Tree::enter`), or one
  that is partly locked could never be locked completely.

**After a batch and not before it.** A change told just before a lock is read after it, when
the folder lists encoded names: the path is not found and loses its rows. A folder unlocked
again before the next round would give the answer known already, and nothing would bring the
rows back on a disk followed whole. Asked after the batch, the folder is found locked and
known as such, so the next round reads all of it. Asked before, a lock that comes while the
batch is read would be missed. It costs about 5 µs for each encrypted folder known.

And between the rounds:

- **What is told below a locked folder is dropped** (`hides`), and so is a path there
  that would be read again. Names can still be changed without the key: `chmod -R` is
  told with encoded names. Nothing is lost, since unlocking has the whole folder read.
- **A folder encrypted while Compass runs** gives no event for it, but the first name
  made in it is told with that folder, whose row is read anyway. If it turns out to be
  encrypted and not known, it is walked, which records it.

## Known limits

- A folder with a version 1 policy shows encoded names when it is read while locked,
  and is not read again when it is unlocked.
- The key is asked for when a whole batch of changes was read. A folder locked and unlocked
  again before that can look as if nothing had happened, and what was not found meanwhile
  is missing until it is read again. That is a fraction of a second, or longer when a large
  folder is walked in the same batch or a scan is running.
- The rounds wait for a scan that is running.
- With inotify, `fscrypt lock` says that files are still in use, because Compass
  watches the folder. Within seconds Compass lets go, and the lock completes by itself
  if no other program has a file open there.
- With inotify, a key that comes or goes between the round and the walk of the scan
  leaves the folder with the watch it had. After unlocking, its changes are then found by
  the scan every 15 minutes; after locking, it stays partly locked while it is watched.
- A root listed inside an encrypted folder is found within 15 minutes of unlocking. A
  listed root that is itself encrypted while Compass runs is known as such from its next
  scan.

Tried with the `fscrypt` tool on Linux 5.10 and 6.12, on ext4 only.
`scripts/service-test.sh` does it in CI on a disk followed whole; with inotify it was
tried by hand.

Part of [compass-service](README.md); back to the overview: [ARCHITECTURE.md](../../ARCHITECTURE.md)
