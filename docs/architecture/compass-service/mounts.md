# `compass-service`: disks and mounts on Linux

`linux/mounts.rs`, `linux/disks.rs`, `linux/btrfs.rs` and `scanner/mounts.rs` (issues #220 and
#221). Linux
has one tree of folders, and what is where in it is in the mount table,
`/proc/self/mountinfo`. `Mounts` is that table: per mount its ID and its
parent's, the device, which folder of the device it shows, the mount point (octal
escapes decoded), the type and the source.

## The disks indexed by default

A service without `roots` (`Roots::FixedDrives`) has one root, and so one unit,
for each disk of the computer (`Mounts::disks`). `/` always is one. Another mount
is one when:

- **It is what its mount point shows.** A mount can be covered by another one, at
  the same place or above it. `at` looks a path up through the table's own parent
  IDs, component by component, as the kernel does, and a mount counts when the
  lookup ends at it. No path is opened, so a network mount that hangs is never
  touched.
- **It is on a block device** (`is_own_disk`): its device number, or for btrfs,
  whose numbers are its own, the device its source names. `zfs` is taken by name.
  The mount point is a folder: containers mount single files.
- **The device stays in the computer** (user decision 2026-12-24): not a loop
  device (a snap, an image), and not one that sysfs calls removable, that hangs on
  a USB bus, or that is an SD card. A volume of LVM or dm-crypt is judged by the
  disks below it (`slaves/`). A disk that sysfs does not know was pulled out
  without being unmounted, and does not count either. A volume that `slaves/` shows
  over several disks (md, LVM) is gone with the last of them: a mirror that lost one goes
  on, and LVM has devices of its own between a mirror and its disks, so the question goes
  down to the disks (`place`).
- **It is not below `/run`**, unless in `/run/media`, where desktops mount disks,
  and not `/sysroot`, which on image-based systems shows the whole disk again.

Two mounts can show the same files: a bind mount, or btrfs subvolumes mounted
inside each other. Of mounts of one device whose folders overlap, one is kept: `/`
first, then the one that shows more. So openSUSE keeps `/` and not the snapshot
folder that contains it. A [snapshot](#btrfs-snapshots) mounted on its own is kept even when a
kept mount contains it, since that one leaves it out.

Left out besides (`left_out_of_the_disks`): `/var/cache`, `/timeshift`, and the
caches and the trash of `/root` and of each folder of `/home`. They are listed at
the start, so an account made later has its cache indexed until the next one.
`exclusions` adds to these, `roots` takes the place of all of it, a removable disk
or network share included.

## Mounts below a root

Another file system mounted below a root is not entered unless it is a root
itself. `left_out_below(root)` compares the mount points with the root as the system
resolves it, and returns them under the root as it is spelled, with the
[snapshots](#btrfs-snapshots) below it.
`UnitScope::as_mounted` adds them to the unit's exclusions, so the scan, the
changes its watch reports and the paths read again all leave them out.

- **Not by device number:** a bind mount has its parent's, a btrfs subvolume has
  one of its own, and reading it touches the mount.
- **A folder mounted on itself is not another file system.** systemd protects a
  service by mounting `/home`, `/root` and the service's own folders onto
  themselves, which would make one disk five. A mount that shows the folder that
  the mount around it has at that same place stays part of it
  (`is_in_its_own_place`).
- **A table that cannot be read is an error, never "no mounts":** the scan of the
  unit fails (`scan.failed`), and a watched change has the unit scanned again.
- **The table is read for each scan and each batch of changes** (56 µs with 38
  mounts). Known limit: the mount point itself has no row.

## btrfs snapshots

A snapshot looks like an ordinary folder and holds every file again. The rule (user
decision 2026-12-22, issue #221): what is mounted is indexed, a snapshot too, since after a
rollback the running system is one; a snapshot found below a root and not mounted is
left out; an ordinary subvolume is indexed; a snapshot listed in `roots` is indexed.

`snapshots_below(root)` asks the volume for its list of subvolumes
(`BTRFS_IOC_TREE_SEARCH`). A snapshot is one whose item tells the transaction it was made
in (the offset of its key, 0 for any other subvolume; `btrfs subvolume list -s` asks the
same), and its handle gives its path. Its parent UUID would not do: a volume made before
btrfs-progs 4.16 has none for its top, so neither have the snapshots of it. The root itself is never below itself, so a mounted or listed one needs no
exception.

- **The list is read with the mount table**, for each scan and each batch of changes.
  The list alone takes 8 ms with 1,000 snapshots.
- **A path that is told and is itself left out has its rows removed** (`watched_delta`). A
  snapshot made just after the list was read is walked with the rest; its creation is
  told after that, and takes it out again. The same goes for a snapshot put where an indexed folder was.
- **A deleted snapshot stays in the list** while a file in it is open, but no longer
  opens (`ENOENT`, `ESTALE`), and is skipped. So is a damaged one (`EIO`, `EUCLEAN`): the walk
  enters it and says what it cannot read, while the rest is indexed. Any other failure is an
  error, like a mount table that cannot be read.
- **Asking for the list takes `CAP_SYS_ADMIN`**, which the service has. A host in a terminal leaves out what is mounted and
  walks into snapshots like any folder.
- **The items of the list are read by hand** (`parse`), after the layout of the kernel's
  `btrfs_tree.h`. Other items lie between those of the subvolumes, so a page that ends among
  them is continued at the same number, not at the next.

Known limits, by the same rule: a subvolume restored from a snapshot is itself a snapshot
and is left out unless it is mounted or listed; so are the later copies that `btrfs receive` makes.
Docker's lowest layers on btrfs are ordinary subvolumes and are indexed, the others are
snapshots and are not. A walk compares each name with every snapshot in turn, so a
thousand of them slow down a scan ([BENCHMARKS.md](../../BENCHMARKS.md#btrfs-2026-12-25)).

## What is mounted and unmounted while it runs

The drive poll reads the table again every 5 s (`Attached::poll_mounts`), and
`changed_since` returns the mount points that show something else: another device
or folder, so options changed by a remount do nothing. The first table is the one
the roots were chosen from, before the first scan. `Scanner::follow_mounts` then does
the first two of these in every round, and the others when a mount point changed:

1. takes out the units of disks that are gone, without a condition, and watches
   what is left;
2. adds the disks that are new (`arrive`), which are scanned on their own;
3. has a unit scanned when something was mounted at one of its roots or above it,
   listed roots included;
4. reads every other changed mount point again in the unit around it
   (`read_again`): the rows of a folder mounted over go, and what an unmount
   uncovers is walked.

**A disk pulled out without being unmounted** (issue #280) stays in the mount table, so
only its device tells of it. The disks are chosen at the start and when the table changed
(`Mounts::disks`); a round without a change only asks which of those are still there
(`Mounts::still_there`), by the mount table, sysfs and the `/dev` node. It reads nothing on the
disks and lists no snapshots: an error there would take a mounted snapshot for a copy, and
its files would leave the index. A disk that one failed read takes out is still one of those
chosen, and the next round brings it back.

- **A disk mounted inside one that is gone** leaves with it and arrives again in the same
  round, the innermost first: the departure takes every row below the outer one, and its
  root out of the coverage.
- **What it costs:** nothing that could be measured: 1.2 ms of processor for each round on the
  test VM with and without it, 2.0 ms with 200 more mounts.

Known limits: a disk whose device cannot be read as the table changes leaves until the next
change; `/`, zfs and a listed root are never asked about; a volume spread over several disks,
not mirrored, stays until the last of them is gone; a btrfs volume over several leaves when
the one that the mount table names is gone, though the others may still serve it.

The poll of the drive letters says nothing here, so `follow_drives` never sees a
disk: a mount point is a name, and the table says at once what it shows.

Part of [compass-service](README.md); back to the overview: [ARCHITECTURE.md](../../ARCHITECTURE.md)
