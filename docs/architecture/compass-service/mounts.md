# `compass-service`: disks and mounts on Linux

`linux/mounts.rs`, `linux/disks.rs` and `scanner/mounts.rs` (issue #220). Linux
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
  without being unmounted, and does not count either.
- **It is not below `/run`**, unless in `/run/media`, where desktops mount disks,
  and not `/sysroot`, which on image-based systems shows the whole disk again.

Two mounts can show the same files: a bind mount, or btrfs subvolumes mounted
inside each other. Of mounts of one device whose folders overlap, one is kept: `/`
first, then the one that shows more. So openSUSE keeps `/` and not the snapshot
folder that contains it.

Left out besides (`left_out_of_the_disks`): `/var/cache`, `/timeshift`, and the
caches and the trash of `/root` and of each folder of `/home`. They are listed at
the start, so an account made later has its cache indexed until the next one.
`exclusions` adds to these, `roots` takes the place of all of it, a removable disk
or network share included.

## Mounts below a root

Another file system mounted below a root is not entered unless it is a root
itself. `mounts_below(root)` compares the mount points with the root as the system
resolves it, and returns them under the root as it is spelled.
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

## What is mounted and unmounted while it runs

The drive poll reads the table again every 5 s (`Attached::poll_mounts`), and
`changed_since` returns the mount points that show something else: another device
or folder, so options changed by a remount do nothing. The first table is the one
the roots were chosen from, before the first scan. `Scanner::follow_mounts` then:

1. takes out the units of disks that are gone, without a condition, and watches
   what is left;
2. adds the disks that are new (`arrive`), which are scanned on their own;
3. has a unit scanned when something was mounted at one of its roots or above it,
   listed roots included;
4. reads every other changed mount point again in the unit around it
   (`read_again`): the rows of a folder mounted over go, and what an unmount
   uncovers is walked.

The poll of the drive letters says nothing here, so `follow_drives` never sees a
disk: a mount point is a name, and the table says at once what it shows.

Part of [compass-service](README.md); back to the overview: [ARCHITECTURE.md](../../ARCHITECTURE.md)
