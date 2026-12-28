# Installing and managing Compass

## Setup program

The setup program is named `Compass_<version>_x64-setup.exe`. Download it from
the [latest release](https://github.com/Darkim2004/Compass/releases/latest) or
[build it from source](#building-from-source).

It installs the service, the `compass` CLI and
the [launcher](LAUNCHER.md) in `C:\Program Files\Compass` (the folder
cannot be changed), adds that folder to the system `PATH`, starts the service
(every fixed drive with a drive letter is indexed until you write
[`config.json`](#configuration-and-management)), adds a Compass shortcut to
everyone's Start menu and, if "Run Compass" stays ticked, starts the launcher
for you. It needs administrator rights and runs on Windows 11 (x64); Windows
10 is not supported. It installs the WebView2 runtime if it is missing. The
setup is not signed yet, so Windows SmartScreen asks for confirmation before
running it.

- **Upgrade** by running a newer setup: the service, the index, the
  configuration and every user's settings are kept. Running launchers are
  closed (the setup asks first) and the new version is started.
- **Updates** come through the launcher (see [Updates](LAUNCHER.md#updates)): it
  downloads a new version in the background and installs it when you choose
  it from its tray menu, which runs the new setup as an upgrade.
- **Uninstall** from Settings > Apps > Installed apps (Compass). It removes
  the service, the programs, the `PATH` entry, the shortcuts and the
  launcher's start-at-login entry of every signed-in user, and keeps the
  index, the configuration and the logs in `%ProgramData%\Compass` and the
  users' launcher settings. Tick **Delete the application data** to also
  delete `%ProgramData%\Compass` and your own launcher settings, history,
  exchange rates and logs (other users' are never touched). A user who was
  signed out keeps a start-at-login entry for a program that no longer
  exists: Windows skips it
  silently at sign-in and lists it in Startup apps as "We couldn't find this
  app"; reinstalling Compass makes it work again, unless that list has turned
  it off in the meantime.
- **Silently**, from an administrator terminal: `setup.exe /S` installs
  (`/R` also starts the launcher, `/NS` skips the shortcuts), and
  `"C:\Program Files\Compass\uninstall.exe" /S` uninstalls, keeping the data.
- Running the setup over an installation made with `compass service install`
  (below) takes it over, keeping its index and configuration.

An installation made by the setup belongs to it: `compass service install`
and `compass service uninstall` refuse to change it and say to run a newer
setup or to uninstall from Installed apps (exit code 2), while
`compass service start`, `stop` and `compass index rebuild` work as usual.

### Install without the setup program

1. [Build](#building-from-source) Compass, or obtain `compass.exe` and
   `compass-service.exe` (keep both files in the same folder, with the
   [launcher](LAUNCHER.md)'s `compass-ui.exe` if you want it).
2. Open an **administrator** terminal in that folder and run:

   ```powershell
   .\compass.exe service install
   ```

   This copies the programs to `C:\Program Files\Compass`, registers the
   `CompassIndexService` Windows service (automatic start, restarts on
   failure) and starts it. By default every fixed drive with a drive letter is
   indexed. To index only some folders, install with
   `.\compass.exe service install --no-start`, write
   [`config.json`](#configuration-and-management), then run
   `compass service start`.

   It also adds `C:\Program Files\Compass` to the system `PATH`, so `compass`
   works in any terminal you open afterwards (terminals already open keep
   their old `PATH`). Searching does not need administrator rights.
3. Open a new terminal and run `compass status` to see indexing progress. While the first scan is
   running you already get results, but they are flagged as incomplete
   (exit code 3).

> The installed service has been validated end to end on a test machine,
> including a whole drive of about 400,000 files. See
> [Validation and current limits](VALIDATION.md).

## Configuration and management

The service stores its database and configuration under
`%ProgramData%\Compass`, writable only by administrators and SYSTEM. To choose
which drives or folders are indexed, or to skip some subtrees, create
`config.json` there:

```json
{
  "roots": ["C:\\", "D:\\"],
  "exclusions": ["C:\\BuildCache"]
}
```

- `roots`: folders or drives to index. Without this file, every fixed drive
  with a drive letter is indexed (network shares, removable drives and volumes
  mounted without a letter are not). The service notices within a few seconds
  when such a drive is connected or removed while it runs: a drive that is
  connected is scanned, and one that is removed leaves the results, without a
  warning. An NTFS drive with a change journal is kept on disk when it is
  removed (in `%ProgramData%\Compass\parked`, for 30 days and 500 MiB at
  most, oldest first), so when it comes back, on its letter or another
  where the configured roots and exclusions are the same, it is brought up
  to date from its journal instead of scanned again. A drive is told apart
  by its volume GUID and serial, not its letter: another drive on a
  letter, or the same drive formatted again, is scanned. After a restart, a
  drive has results once it is brought up to date from its journal, or, when
  it is scanned, once its scan has read its names (on NTFS, before their
  sizes and dates are read); nothing older is shown meanwhile. A listed root
  whose drive is not connected is left out with the warning
  `scan.drive_missing`, so `compass` exits with 3 until the drive is back;
  it is scanned as soon as it is. A drive that is there but that the service
  cannot open has the warning `scan.drive_unreadable`, and `compass` exits
  with 3 for that too. This is so for a drive BitLocker keeps locked, which is
  indexed once you unlock it. The drive Google Drive creates is not indexed,
  because only your own account can open it, and that is no warning when
  drives are found automatically: `compass status` only notes it
  (`scan.drive_unsupported`). A drive the service watches (one without
  a change journal, such as an exFAT stick) can be safely removed while the
  service runs: the service lets go of it when Windows asks. A removal
  that comes while the service is reading that drive (a scan of it) is
  still refused; try again once the scan is done. A listed folder that is a
  link (a junction, a symbolic link or a mounted folder, or a folder under
  one) can be a root too. It is not followed through a change journal but
  watched, and read again every 15 minutes and at every start, while the
  rest of its drive is followed as usual. A drive such a folder leads to
  cannot be safely removed while the service runs.
- `exclusions`: subtrees that are never indexed.
- `create_journals` (default `true`; `false` turns it off): when a fixed NTFS
  drive has no change journal, the service creates one during that drive's
  scan, so the drive is followed through it and resumed at the next start
  instead of being scanned again at every start. It does so only for a fixed
  NTFS drive that is not read-only, never for a removable drive, and not for
  a listed folder that is a link. It asks for a journal of 32 MiB with an
  8 MiB allocation delta. Windows may make it smaller on a small drive: in our tests a 4 GB
  drive got 2 MiB and a 12 GB one 4 MiB, while drives of 64 GB and more got
  32 MiB. The sizes it gave are reported. An existing journal is never
  changed. A journal
  deleted while the service runs is created again at that drive's next scan,
  which the deletion causes. A created journal is reported in `compass
  status` as the info condition `scan.journal_created` until that drive is
  scanned again. With `false`, such drives are walked and watched, and rescanned
  at every start and every 15 minutes, as an exFAT drive is.

Restart the service after editing the file. Management commands need an
administrator terminal:

| Command | Effect |
| --- | --- |
| `compass service install` | install, configure and start the service, and add `C:\Program Files\Compass` to the system `PATH`; the CLI and the [launcher](LAUNCHER.md) are installed too when they are beside it |
| `compass service install --no-start` | install and configure, but do not start, so you can write `config.json` first (it still starts automatically at the next boot) |
| `compass service start` / `stop` | start or stop the service |
| `compass service uninstall` | remove the service; the programs in `C:\Program Files\Compass` (and their `PATH` entry) and the data in `%ProgramData%\Compass` (index, configuration, logs) are kept |
| `compass service uninstall --purge` | remove the service, the programs, their `PATH` entry and all its data; close the running launchers and remove their start-at-login entry for every signed-in user; delete your own launcher settings, history, exchange rates and logs (other users' are kept) |
| `compass index rebuild` | discard the current index and rescan everything; it prints ``Rebuild started; `compass status` shows its progress.`` once the service has accepted it |
| `compass status` | show index status (no elevation needed) |

Run from a terminal without administrator rights, a `compass service` command
does nothing and says that administrator rights are required (exit code 2):
open the terminal with "Run as administrator" and run it again. `start` and
`stop` fail when the service is not installed; `uninstall` then succeeds and
says the service is not installed (with `--purge`, it still removes the
programs and data).

If you run `uninstall --purge` with the installed `compass.exe` itself, that
file is still running and cannot be deleted. It is moved to your temporary
folder and Windows deletes it at the next restart.

Security notes: the service listens only on a local named pipe; it serves
searches, status and (for administrators) rebuilds, and nothing else. Names of
files in restricted folders may appear in results, but no file contents are
exposed. The CLI refuses to talk to a pipe not owned by SYSTEM or
Administrators, so another program cannot pose as the service.

The service logs to `%ProgramData%\Compass\logs\service.log` (readable by
administrators; about 1 MB, with one older copy kept as `service.log.1`). A
line is the time, a level (`INFO`, `WARN`, `ERROR` or `FATAL`), the code of the
condition it reports when it reports one, and the message, so the log says
what `compass status` says. A character of a name that is not valid Unicode is
written as in [`--json`](CLI.md#names-that-are-not-unicode).

If the service stops because it cannot start or serve, it logs a `FATAL` line
and the Service Control Manager records a service-specific exit code, which
Event Viewer shows without opening the log:

| Exit code | Cause | Code in the log |
| --- | --- | --- |
| 1 | any other failure | `host.failed` |
| 2 | the data directory `%ProgramData%\Compass` cannot be created or protected | `host.data_directory` |
| 3 | `config.json` cannot be read or is invalid | `host.configuration` |
| 4 | the pipe cannot be served, for example another process already owns its name | `host.pipe` |

Windows restarts the service after a failure (after 5 s, then 30 s).

## Building from source

Install stable Rust with the Windows MSVC toolchain and Visual Studio C++ Build
Tools, then:

```powershell
cargo build --workspace --release
cargo test --workspace
```

Both executables are produced in `target\release`. The optional
workspace-local GNU toolchain can be selected with `. .\scripts\dev-env.ps1` in
a PowerShell session that permits local scripts.

The setup program needs the MSVC toolchain and Node.js 24 as well. From the
repository root:

```powershell
cd ui; npm ci; cd ..
powershell -ExecutionPolicy Bypass -File scripts\build-installer.ps1
```

It builds the three programs in release mode and writes
`target\release\bundle\nsis\Compass_<version>_x64-setup.exe` (Tauri's CLI
downloads NSIS the first time). `-TargetDir <folder>` builds elsewhere, for
example while a launcher runs from `target\release`.

## Linux: packages

From version 1.4.0, each [release](https://github.com/Darkim2004/Compass/releases/latest)
has a package with the `compass` command, [the launcher](LAUNCHER.md#on-linux) and
[the service](#linux-as-a-service) that both search. Download the package for your system
and install it from that folder:

```bash
sudo apt update && sudo apt install ./compass_*_amd64.deb       # Debian, Ubuntu, Mint
sudo dnf install ./compass-*.x86_64.rpm                         # Fedora, RHEL
sudo zypper install --allow-unsigned-rpm ./compass-*.x86_64.rpm # openSUSE
```

They are for x86-64 and need Linux 5.10, systemd 247 and glibc 2.30 or later, which
Debian 11, Ubuntu 22.04, Fedora, openSUSE Leap 15.6 and RHEL 9 have. They are not signed.

**The launcher** also needs glibc 2.34, GTK 3 and WebKitGTK 4.1. The libraries come with the
package unless your system does not install what a package recommends. Then add
`libwebkit2gtk-4.1-0` and `libglib2.0-bin` with `apt`, `webkit2gtk4.1` with `dnf` or
`libwebkit2gtk-4_1-0` with `zypper`. It installs updates with `pkexec`, which is the package
`pkexec`, or `polkit` on Fedora and openSUSE. The repositories of Debian 11 and RHEL 9 have no
WebKitGTK 4.1: the service and the command work there, the launcher does not. A computer without a desktop needs none of this:
`sudo apt install --no-install-recommends ./compass_*_amd64.deb`.

The service starts at once and with the computer. Start **Compass** from the applications
menu, or run `compass report`. Every account finds what is in the folders it can open;
[the group `compass`](#linux-as-a-service) is for those that are to find everything.

**To update**, choose Install in [the launcher](LAUNCHER.md#on-linux), or install the newer
package in the same way as the first; `compass status` says when there is one. The index, the configuration and the group stay, and a service that you disabled
stays disabled.

**To remove it:** `sudo apt remove compass`, or the same with `dnf` or `zypper`, keeps the
index, the log and the configuration for another installation. `sudo apt purge compass`
deletes them too, with the group and the service's account. After `dnf` or `zypper`, that is:

```bash
sudo rm -rf /var/lib/compass /etc/compass
sudo userdel _compass
sudo groupdel compass
```

Each account keeps its launcher's settings, log and history, in `~/.config/compass`,
`~/.local/share/compass` and `~/.config/autostart/dev.compass.launcher.desktop`. Delete them
by hand if you want them gone.

**If it says that Compass is installed by hand**, change over like this. The index and the
configuration are kept:

```bash
sudo systemctl disable --now compass
sudo rm /etc/systemd/system/compass.service /etc/sysusers.d/compass.conf
sudo rm /usr/local/bin/compass /usr/local/bin/compass-service
```

**If one of the scripts of an `.rpm` fails**, solve what it reports, then remove the package
and install it again: an upgrade does not repeat all that a first installation does.

**If it says that the account or the group belongs to another program**, look at them with
`getent passwd _compass` and `getent group compass`. Compass can be installed once they
have another name or are gone.

## Linux: from source, in the foreground

Without installing anything, a host that you start in a terminal lets `compass` search
your own files. [The service](#linux-as-a-service) is for the whole computer. Both need
Linux 5.10 or later and, to build, a C compiler and Rust 1.89 or later (from
[rustup](https://rustup.rs); a distribution's own may be older):

```bash
cargo build --release -p compass-service -p compass-cli
target/release/compass-service --foreground   # Ctrl+C stops it
```

Then, in another terminal:

```bash
target/release/compass report
```

The host follows changes while it runs. Each start reads everything again, and
until that ends results are incomplete (exit code 3). It ends with its terminal,
under `nohup` too.

The index and the log (`logs/service.log`) are in `~/.local/share/compass`, or
`$XDG_DATA_HOME/compass`. The configuration is
`~/.config/compass/config.json`, or `$XDG_CONFIG_HOME/compass/config.json`; you
create the folder and the file if you need them. The host's first line of output
names both places. To remove Compass, stop the host and delete the two folders.

**What is indexed.** Your home folder, hidden files included, without the cache
folder (`~/.cache`), the trash, and whatever is mounted inside it, such as
another disk or a network share. To choose, write `config.json` and restart the
host:

```json
{
  "roots": ["/home/ada", "/mnt/photos"],
  "exclusions": ["/home/ada/.cache", "/home/ada/.local/share/Trash"]
}
```

- `roots` takes the place of the home folder and of what is left out with it:
  to keep both and add a disk, list the home, the disk and the two exclusions,
  as above. Without `roots`, your `exclusions` are added to those two.
- Write full paths: `~` is not expanded here.

**Who can search it.** Only your own account; run `compass` without `sudo`. The
host and the command meet on a socket in `$XDG_RUNTIME_DIR`, which your login
session sets. Where it does not exist, as under `su`, in a cron job or in a
container, set `COMPASS_SOCKET` to the same full path for both, in a folder only
you can write to. A second host needs a `COMPASS_SOCKET` of its own, and a
`COMPASS_DATA_DIR`: a folder for its index, log and `config.json` together.

**The limit on watched folders.** Linux watches one folder at a time, and limits
how many an account may watch, editors and desktop included. Compass takes at
most 80% of that limit. If you have more folders, none of them is watched:
changes are found by a scan every 15 minutes, results count as incomplete, and
`compass status` shows `watch.unavailable` with the command that raises the
limit.

**Known limits.**

- A folder the host cannot read makes every search exit with 3. `compass
  status` names it; if it is meant to be unreadable, such as the storage of
  rootless containers, exclude it.
- If your home folder is reached through a symbolic link, search below it with
  `--under ~/work` rather than `--under .`: the system gives the current folder
  its real name, and the index has the one through the link.
- Changes another computer makes on a network share are found by the scan every
  15 minutes.
- A root or an exclusion whose name is not UTF-8 is written in `config.json` as
  [`--json` prints it](CLI.md#names-that-are-not-unicode).

## Linux: as a service

The service starts with the computer, indexes all its disks, and answers
every account with what that account can open. [A package](#linux-packages) installs it; on other distributions
with systemd, install it [by hand](#installing-the-service-by-hand).

**Who can search it.** Every account, and it finds only what it could see by itself: the name,
size and dates of what is in the folders that it can open. A folder that it can
pass through but not list, such as `/home` with the mode 0711, hides the names directly in it, but not
what is in an open folder further down. What counts is the owner, the group, the mode and
the ACL of each folder; a change of these counts within a second or so on a followed disk,
or once a scan that is running has ended, and from the next scan elsewhere. SELinux, AppArmor and the ACLs
of NFSv4 are not asked. If you list `roots`, give the real path of a folder: below a listed link only root and the group find anything.

root and the members of the group `compass` find every name, also in folders that they cannot
open, and so does every program that they run. Add an account with
`sudo usermod -aG compass NAME`; it counts from its next sign-in. Only root can ask for a rebuild
(`sudo compass index rebuild`).

**What is indexed.** Every disk inside the computer, wherever it is mounted, hidden
files included; one that is mounted or unmounted later is added or left out within
seconds. A disk pulled out without being unmounted leaves the results too, once Linux says
that its device is gone
([limits](architecture/compass-service/mounts.md#what-is-mounted-and-unmounted-while-it-runs)).
Not indexed unless you list them: USB disks and sticks, SD cards, network
shares, and images such as snaps. A share, or a folder that a user
mounted through FUSE, is read with the rights that it gives to `_compass`, which can be
fewer than root's. Left out are `/var/cache`, the copies in
`/timeshift`, and the cache and trash of each account. The cache of an account made
while the service runs is left out from its next start.

**Snapshots on btrfs** are left out, or each file would be found once per snapshot. The log
says how many there are below each disk. One that is mounted is indexed, and so is a
system started from one. A subvolume that was *restored* from a snapshot still counts as
one: if its files are missing from the results, mount it on its own or list it in
`roots`, together with the other folders to index. A host started in a terminal cannot
tell snapshots apart: give it their folder as an exclusion.

A folder mounted in two places, as with `mount --bind`, is found in one: where
more of its disk is shown. To choose another place, list `roots`.

To choose, write `/etc/compass/config.json` and run `sudo systemctl restart compass`. It has the same form as above: `exclusions` are
added to what is left out, and `roots` takes the place of the disks and of
everything left out with them.

```json
{ "exclusions": ["/var/lib/docker", "/var/lib/containerd"] }
```

This example leaves out Docker's storage, which is indexed otherwise, images
and containers included. A new installation of Docker 29 or later keeps images and the
writable layers of containers in `/var/lib/containerd`, and the rest, such as volumes, in
`/var/lib/docker`, where an older one keeps everything by default.

**If it does not work.** `systemctl status compass` says why it did not start;
`status=217/USER` or `216/GROUP` means that the account `_compass` or the group
`compass` does not exist: `sudo systemd-sysusers compass.conf` makes them. The log is
`/var/lib/compass/logs/service.log`: read it with `sudo`. While a host you
started in a terminal runs, `compass` asks that one, not the service.

**How changes are followed.** Disks with ext4, XFS or btrfs are followed whole, with no
limit on folders and no scan every 15 minutes. Other disks are watched folder by
folder, as [above](#linux-from-source-in-the-foreground), with the same limit, which
counts for `_compass` here, apart from yours: you may have to raise it. The known limits above hold too.

On a disk followed whole, these are noticed only at the next start or after
`sudo compass index rebuild`:

- the size and date of a file that another computer keeps open over NFS, on a disk that
  this one shares, and goes on writing after this one has restarted;
- before Linux 6.5, the size and date of files written inside containers, which leaving
  out their storage as above avoids;
- the size and date of a file that has several hard links, when it is written through one that is
  not indexed, is removed right after, or is in another of the listed folders.

**Encrypted folders.** The files of a home or another folder encrypted with `fscrypt`
are found within seconds of unlocking it, as at a login, and no longer found within
seconds of locking it. The folder itself is always found.

- A host started in a terminal watches folders one by one, so `fscrypt lock` says that
  files are still open. Compass lets go within seconds, and the lock then completes by
  itself if no other program has a file open there.
- A folder with an old version 1 policy (`fscrypt status FOLDER` shows
  `policy_version:1`) is not followed like this: while it is locked, meaningless names
  can show in the results.

### Installing the service by hand

Not together with a package. It needs x86-64, arm64 or RISC-V (64 bits), and systemd 247 or later.

If `getent group compass` or `getent passwd _compass` prints a line before the first
installation, another program uses that name: do not go on, or the members of that group
will see every indexed name.

In the folder where you [built](#linux-from-source-in-the-foreground) Compass:

```bash
sudo install -m 755 target/release/compass target/release/compass-service /usr/local/bin/
sudo install -m 644 packaging/linux/compass.service /etc/systemd/system/
sudo install -D -m 644 packaging/linux/compass.sysusers /etc/sysusers.d/compass.conf
sudo systemd-sysusers compass.conf
sudo install -d /etc/compass
sudo systemctl daemon-reload
sudo systemctl enable --now compass
```

`systemd-sysusers` makes the group `compass`, whose members [find every name](#linux-as-a-service),
and `_compass`, the account under which the service runs. Then run `compass report`.

To update Compass, build it and repeat the first four commands, then:

```bash
sudo systemctl daemon-reload
sudo systemctl restart compass
```

This is also how to pass from a version that ran as root: its folder is taken over.

**To remove it**, with its index, log and configuration:

```bash
sudo systemctl disable --now compass
sudo rm /etc/systemd/system/compass.service /etc/sysusers.d/compass.conf
sudo rm /usr/local/bin/compass /usr/local/bin/compass-service
sudo rm -rf /var/lib/compass /etc/compass
sudo systemctl daemon-reload
sudo userdel _compass
sudo groupdel compass
```
