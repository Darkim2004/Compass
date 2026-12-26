# `compass-service`: host lifecycle

**`host.rs`**, **`windows/service_manager.rs`** and **`linux/service.rs`** own
process start to process exit.

- `run_service` (`service_manager.rs`) hands control to the SCM dispatcher,
  which calls `service_main` on a new thread. `service_main` registers the SCM
  control handler (Stop/Shutdown) as the stop source and reports
  `StartPending`.
  `run_foreground` (`host.rs`) skips the SCM and stops on Ctrl+C.
- Both call `run_host` with the stop channel and a `report` callback, which
  gets each `HostProgress`: `Running` once the listener's thread is started,
  `Stopping(1)` when a stop is asked for and `Stopping(2)` when the listener
  has ended. `service_main` turns them into SCM statuses; the foreground
  ignores them.
- `service_main` finally
  reports `Stopped` with exit code 0, or a *service-specific* code on failure,
  so that Windows applies the configured restart actions. The code says why
  (`HostFailure`, attached to the error as context where the failure arises,
  and found at any depth of the chain), so the SCM and the event log show the
  cause without the service log:

  | Exit code | Cause | Logged as |
  | --- | --- | --- |
  | 1 | any other failure | `FATAL host.failed` |
  | 2 | the data directory cannot be created or protected | `FATAL host.data_directory` |
  | 3 | `config.json` cannot be read or is invalid | `FATAL host.configuration` |
  | 4 | the pipe (on Linux the socket) cannot be served, for example the first instance is owned by another process, another host serves the socket, or the listener failed | `FATAL host.pipe` |

  `run_host` logs the failure before the status is reported, with the `FATAL`
  level; the service never sends a fatal condition in a reply ([§5.1](../../ARCHITECTURE.md#51-conditions)).
  In the foreground the log mirrors that line to stderr, so `run_host` then
  returns the `Reported` marker instead of the error, and `main` exits with
  code 1 without printing it again; an error raised before any `FATAL` line
  (the Ctrl+C handler, an unsupported platform) is returned and printed as it
  is.
- `host` performs the startup sequence in [§4.1](../../ARCHITECTURE.md#41-startup), waits for a stop, and shuts
  down cleanly ([§4.5](../../ARCHITECTURE.md#45-shutdown)). It drives the platform's `Listener`
  ([IPC](ipc.md)): `open` just before the scanner starts, `serve` on the
  `compass-pipe` thread and `wake` once the stop flag is set. `open` claims the
  socket or the pipe's name, so a second host stops before it opens the first
  one's `index.db`. The host keeps the listener until the scanner has ended, since
  on Linux it holds the lock that keeps the next host out. On Windows the name is
  free as soon as `serve` returns: a foreground host started while another is
  still saving gets it, and both use the data folder until the first has ended.
- On Linux SIGTERM and SIGHUP stop a host as Ctrl+C does, in the foreground too,
  so it ends with its terminal even under `nohup`. Any other signal ends the
  process at once. Either way its socket stays, and the next host removes it.

### The service on Linux

`linux/service.rs`, and `compass.service` and `compass.sysusers` in `packaging/linux`
(issues #220 and #269). The unit starts `compass-service` without arguments, which runs
the same host under an account of its own, `_compass`, with `foreground` false.

- **`Type=notify`**: `HostProgress::Running` sends `READY=1` to `NOTIFY_SOCKET`,
  one datagram, so `systemctl start` fails when the configuration is wrong or the
  socket is taken. The error is also printed, for the journal; the exit code is 1.
  A missing account or group fails sooner, in systemd itself (`217/USER`,
  `216/GROUP`), so Compass never looks either of them up (issue #275).
- **The account** is made by the `sysusers` file, with the group. Its name has the
  underscore that marks a system's account, so that it is never a person's, whose groups
  the service would then have. Not `DynamicUser`: it brings `PrivateTmp`, which replaces
  `/tmp` and `/var/tmp`, and their files would be missing from the index. systemd gives
  the account `/var/lib/compass`, with all that is in it when the folder belongs to
  another one, as after a version that ran as root, and `/run/compass`.
- **It does not start as root, nor without systemd**: files of root's in
  `/var/lib/compass` could not be written by the service afterwards.
- **`/etc/compass` is root's**, made by the package or by hand:
  `ConfigurationDirectory` gives the folder that it creates to the account.
- **Two capabilities**: `CAP_DAC_READ_SEARCH`, to list every folder, and
  `CAP_SYS_ADMIN`, to [follow a whole disk](fanotify.md), given by
  `AmbientCapabilities`, since the account has none. The second could mount a
  disk again to write to it, but `@system-service` has no system call that mounts;
  the three that fanotify needs are added to it, and `seccomp`, for the service's own filter.
- **What the unit protects from is a mistake, not a break-in.** The disks mounted at
  its start are read-only to it but for its own folders, and the unit gives it no
  network sockets. As root it could still have systemd start a program with every right,
  and open root's files for writing by their handles, through the writable folder it has
  on the same disk. The account is refused both (tried on Ubuntu 24.04 inside the unit's
  confinement). The ways to root's files that were found for `CAP_SYS_ADMIN` are closed by
  the service itself, next. What stays is that it reads every file, whatever it holds.
- **The service refuses itself what it does not use** (`narrow.rs`, issue #284): a seccomp
  filter, set before the first thread, whose refusals are `EPERM` and which nothing can take
  away again. `CAP_SYS_ADMIN` lets a program do much that has nothing to do with Compass, and
  `SystemCallFilter=` cannot look at the arguments of a call:
  - `fanotify_init` is let through only in the form that `fanotify.rs` uses, whose events
    carry handles. Other forms hand out descriptors of the files that others open, writable ones too.
  - `ioctl` is let through for three requests: btrfs's tree search and the two of
    [encrypted folders](encryption.md). Others type into someone's terminal, open any file of an
    XFS disk for writing, or freeze a disk. Rust, SQLite and glibc make none that the service needs.
  - Refused altogether, since Compass never calls them: setting and removing extended
    attributes (the kernel asks for the capability alone for `trusted.*` and `security.*`,
    which overlayfs and so Docker obey), `shmctl`, `semctl` and `msgctl` (they take over what is
    root's), `sendmsg` and `sendmmsg` (they can name another process as the sender), and
    `io_uring_setup` (a ring does much of this without the calls that a filter sees).

  Each was tried inside the unit's confinement, before and after. It is a list of what was
  found, not a proof that the capability serves nothing else: `madvise` can put pages of memory
  out of use and `ioprio_set` can put the service's own reads first, a program may trust a peer
  for its capabilities alone, and a later kernel may ask for the capability elsewhere.

  **For a new `ioctl` or privileged call, check that the unit and `narrow.rs` both let it
  through**, and change the one that does not: it would fail with `EPERM` in the service and
  nowhere else. A kernel without seccomp, or an older unit, stops the service at its start. A
  foreground host has no filter, only the rights of who starts it.
- **Beyond the disks:** `ProtectSystem=strict` leaves out `/dev`, `/proc` and `/sys`,
  a raw disk and the program that the kernel starts at a crash (`core_pattern`) included.
  The account may write little there, and `DevicePolicy=closed`,
  `ProtectKernelTunables` and `ProtectControlGroups` close it. `PrivateDevices`,
  `PrivateTmp` and `ProtectKernelModules` are left out on purpose, since
  they replace folders, which would then be missing from the index.
- **`Group=compass`** is who may connect ([IPC](ipc.md)); the files it writes stay
  its own alone (`UMask=0077`, and 0700 on `/var/lib/compass`, which the host sets
  too).
- Starting, stopping and removing it is `systemctl`'s, so `manage_service` refuses.
  `ExecStart` has no path: systemd finds the program in `/usr/local/bin`, where the
  guide puts it, or `/usr/bin`, where the packages do.
- Every start reads everything again: there is no journal to resume from.

### The Linux packages

`packaging/linux/nfpm.yaml` describes the `.deb` and the `.rpm` (issue #224), which
`scripts/build-packages.sh` makes with [nfpm](https://nfpm.goreleaser.com). The unit and the
`sysusers` file are those of an installation by hand. The service and the command are
linked with Debian 11's glibc, the oldest supported; the launcher with Ubuntu 22.04's, the
oldest system with WebKitGTK 4.1. What only the launcher needs is recommended, not
required, so that a server and Debian 11 can have the rest. Its desktop entry and the file
for the session bus are described with [the launcher](../compass-ui-linux.md#one-launcher-per-session).
Both formats share four scripts, which tell what
happens from their arguments: `dpkg` gives a word and the version there was, `rpm` how many
versions there will be. A first installation is `configure` without a version, or `1`. For a
`.deb` installed again after a removal without purge `postinst` gets its version, as in an
upgrade; only `preinst` can tell the two apart (`install`, `upgrade`).

- **`preinstall.sh`** refuses, unless it is an upgrade, a group `compass` or an account
  `_compass` of another program, whose members would see every indexed name. The account's
  description, "Compass file index", tells ours, which a removed package leaves behind.
  The group cannot be replaced meanwhile: `groupdel` refuses an account's primary group.
  So what a purge deletes is always Compass's. It also refuses a unit in
  `/etc/systemd/system`, which would be used in place of the package's.
- **`postinstall.sh`** enables the service on a first installation only, by `systemctl enable`:
  the presets of Fedora and openSUSE would leave it off. For a `.deb`, `deb-systemd-invoke`
  starts or restarts it, unless it is disabled and does not run, or `policy-rc.d` forbids it.
  Without systemd running, as in an image being built, it is only enabled. A
  service that does not start does not fail the installation, or a wrong `config.json` would
  leave the package half configured.
- **The group:** `sudo` leaves `SUDO_USER` to the scripts through `apt`, `dnf` and `zypper`.
  `gpasswd -a` takes an account of a domain too, which `usermod` does not find. An upgrade adds
  nobody, so whoever was taken out stays out.
- **`preremove.sh` and `postremove.sh`**: the service is stopped with `systemctl`, since a
  `policy-rc.d` could have `deb-systemd-invoke` leave it running without its files. A
  removed `.deb` keeps the link that enables the service, as Debian's own packages do, and
  purge deletes it with the data, the account and the group.
- `dnf` cuts what a script prints at 76 characters, so the lines are shorter.

**`config.rs`** decides where data lives and what gets indexed.

- `data_dir`: `%ProgramData%\Compass` for the service, `/var/lib/compass` on Linux; in the foreground,
  `COMPASS_DATA_DIR` or `.\.compass-dev`. On Linux the foreground host is what
  a user runs, so without the variable it is `$XDG_DATA_HOME/compass`
  (`~/.local/share/compass`).
- `config_dir`, where `config.json` is: the data directory, but on Linux
  `/etc/compass` for the service, and
  `$XDG_CONFIG_HOME/compass` (`~/.config/compass`) for a foreground host
  without `COMPASS_DATA_DIR` (user decision 2026-12-24). The variable keeps
  everything in one folder, so that a second host shares nothing with the first.
  The host never creates the configuration folder.
- `configured_settings` reads `config.json` (`roots`, `exclusions`,
  `create_journals`). `create_journals` is a boolean, true when the file or
  the key is missing: whether the service creates the change journal of an
  NTFS volume that has none ([indexing](indexing.md), issue #95). In the
  foreground it also applies `COMPASS_ROOTS` (replaces the roots) and
  `COMPASS_EXCLUSIONS` (adds to them); both are separated by `;`, or by `:` on
  Linux. Every path is made absolute once, so later comparisons are simple; on
  Linux by the walk's own rule (`lexical_absolute`), which also resolves `..`,
  so that units, exclusions and rows agree. It returns `Settings`
  (`roots`, `exclusions`, `create_journals`), where `roots` is a `Roots`:
  `Listed` (the configured roots; with none, the foreground's default, below)
  or, for the service with no configured roots, `FixedDrives`,
  which the scanner resolves to the fixed drives mounted now and follows as
  drives come and go ([indexing](indexing.md)); on Linux to the
  [disks of the computer](mounts.md#the-disks-indexed-by-default), with the caches
  and the snapshots added to the exclusions.
- **The foreground's default** is the current directory on Windows, and the home
  folder on Linux (`home_scope`), hidden files included, without
  `$XDG_CACHE_HOME` (`~/.cache`) and the trash (`$XDG_DATA_HOME/Trash`,
  `~/.local/share/Trash`). A variable that is relative is ignored, as the
  specification asks, and a folder that is the home or holds it is not left out,
  since nothing would remain. A home that is not known is a configuration error.
- The host always adds its own data directory to the exclusions, so it never
  indexes its own database and log.

**`install.rs`** implements `manage_service(ServiceCommand)`, which returns
messages for the caller to print.

- **Every command** first checks that the process's token is in
  Administrators (`is_administrator`), before it connects to the Service
  Control Manager or touches a file. Without the rights it fails with one
  sentence naming the command and "Run as administrator", instead of the
  Service Control Manager's bare "Access is denied". A filtered UAC token, as
  in a terminal not run as administrator, does not count.
- **Opening the service** (`installed`) tells "not installed"
  (`ERROR_SERVICE_DOES_NOT_EXIST`) apart from any other failure, which is
  reported with its detail and never taken for "not installed". Start and
  stop fail with a message when the service is not installed.
- **Install** requires that the service does not exist yet. It creates
  `C:\Program Files\Compass` with an ACL (SYSTEM and Administrators full
  control; Users read and execute), and copies `compass-service.exe` and,
  when present, `compass.exe` and the launcher's `compass-ui.exe` next to it
  (`distribution_executable` finds them). A launcher still running from an
  earlier copy (a plain uninstall keeps the programs) is ended first
  (`running.rs`), since its executable cannot be overwritten while it runs.
  It then registers an auto-start LocalSystem service launched with
  `--service`, and configures recovery (restart after 5 s, then after 30 s,
  failure count reset daily, also on non-crash failures). It creates and
  protects the data directory, and adds the install directory to the
  machine `PATH` (`path_env.rs`, below). Finally it starts the service, unless
  `--no-start` was given. In that case it returns a message naming
  `config.json`, so the roots can be set before anything is indexed. An
  existing `config.json` is left alone.
- **Stop** sends a stop and polls for up to 30 s. Start and stop fail with
  `NotInstalled` when there is no service, and `compass-service.exe` then
  exits with `EXIT_NOT_INSTALLED` (2) instead of 1, which the setup program
  relies on (below).
- **`InstallerPrepare`** runs before the setup replaces the files: it ends
  the launchers running from the install directory in every session
  (`end_launchers`, `running.rs`), failing before anything else changes if
  one cannot be ended, then stops the service, with `NotInstalled` (exit 2)
  when there is none.
- **Uninstall** stops and deletes the service if it exists, keeping the
  install and data directories. When the service is already gone it still
  succeeds, and says that it is not installed.
- **Uninstall `--purge`** first removes the launcher (`remove_launcher`):
  it ends every launcher running from the install directory, in every
  session, and removes its startup entry from every loaded user hive where
  the entry starts that executable (`startup.rs`). It then deletes both
  directories (`purge_directory`), the current account's own launcher files
  (`%APPDATA%\Compass`, `%LOCALAPPDATA%\Compass` and the WebView2 folder
  `%LOCALAPPDATA%\dev.compass.launcher`; other users' are never touched) and
  the `PATH` entry. A plain uninstall keeps the programs, so it keeps the
  `PATH` entry and the users' startup entries, which stay valid. A failure to
  end a launcher or to remove an entry is reported as a message and does not
  stop the purge.
  Deletion never follows junctions or symlinks out of them (a purged
  directory that is itself one loses only the link), and retries for
  about 3 s while the stopping service still holds its files. A running
  executable cannot be deleted, so when the CLI doing the purge is the
  installed copy, it is renamed into `%TEMP%` (renaming a running image is
  allowed) and scheduled for deletion at the next restart with
  `MoveFileExW(MOVEFILE_DELAY_UNTIL_REBOOT)`. The install directory is then
  removed at once, so an immediate reinstall is unaffected. Only if that
  rename fails are the executable and directory scheduled in place.
- **One owner per installation** (user decision, 2026-11-22). The setup
  program owns the installation when its Installed apps entry
  (`HKLM\...\Uninstall\Compass`, named after `SETUP_PRODUCT_NAME`, which a
  launcher test ties to `productName`) has an `InstallLocation` naming
  `%ProgramFiles%\Compass` and its `uninstall.exe` is there (`setup_owns`).
  Then `install` and `uninstall [--purge]` refuse before doing anything
  (`refuse_if_setup_owned`), pointing to a newer setup or to Installed apps,
  since either would leave that entry stale; `start`, `stop` and `rebuild`
  work. An installation made by `compass service install` keeps every
  command. The entry is read in the 64-bit view of `HKLM`; one left behind by
  a setup whose files are gone does not count. `installed_by_setup(exe)`
  says whether `exe` lies directly in `%ProgramFiles%\Compass` while the
  setup owns it: only such a copy can be upgraded by running a newer setup,
  which is what the launcher's updater does. `setup_versions` returns the
  entry's two versions: `completed`, `CompassVersion`, which the hooks write
  once `--installer-setup` succeeded (a setup that failed partway leaves the
  earlier version there, with some programs already replaced), and
  `displayed`, `DisplayVersion`, which the template writes once the files are
  copied; a passive setup of an older version refuses to run (a downgrade).
- **`InstallerSetup`** runs from the install directory (it refuses anywhere
  else) after the setup has copied the files. It protects the directory,
  then `register_service`, shared with `install`, creates the service or
  updates an existing registration with `change_config` (an upgrade, or a
  CLI installation being adopted), sets recovery, prepares the data
  directory and the `PATH` entry, and starts the service unless it runs. It
  copies nothing: the files are the setup's.
- **`InstallerRemove`** is what the setup's uninstaller runs before it
  deletes the files: the service is stopped and deleted, the launchers are
  ended and their startup entries removed (`remove_launcher`), and the `PATH`
  entry is removed; with `purge`, the data directory and the current
  account's launcher files are deleted too. The install directory is left to
  the uninstaller.

**The setup program** is Tauri's NSIS bundle of the launcher, configured by
`crates/compass-ui/tauri.installer.conf.json` (merged over `tauri.conf.json`
only by `scripts/build-installer.ps1`, so ordinary builds never need its
files): per-machine, the CLI and the service as `externalBin`, WebView2's
download bootstrapper, and `installer/hooks.nsh`. Tauri's template copies the
files, writes the Installed apps entry, creates the all-users Start menu
shortcut with the AppUserModelID `dev.compass.launcher` (so notifications are
attributed to Compass), ends running launchers through the Restart Manager
(asking first in the GUI) and offers "Run Compass" on its finish page, which
starts the launcher with the shell's unelevated token (`RunAsUser`). The hooks
add the rest, all through `compass-service.exe`:

- the install directory is fixed at `%ProgramFiles%\Compass` (user decision,
  2026-11-22): `.onVerifyInstDir` keeps Next disabled for any other folder,
  the directory page says why, and the install section refuses another one
  (a silent `/D`). A folder Users can write to would let them replace the
  LocalSystem service before its ACL is set;
- before the files are copied, `compass-service.exe --installer-prepare`
  from the installed copy (`CompassPrepareUpgrade`), since the running
  service and launchers hold their executables. The template's own check
  that follows uses the Restart Manager, which reaches only the setup's
  session: a launcher of another session made it abort after the service had
  been stopped, leaving the old version with its service stopped (seen on
  the VM, 2026-11-24, with a silent setup exiting 0). Exit code 0 or 2 (no
  service) goes on. Exit code 1 is an installed copy built before the flag
  existed, which refuses it as an unknown argument: the hook stops its
  service with `--stop`, as setups did before, and leaves its launchers to
  the template's check. That `--stop` exits with 1 both without a service
  and after a failed stop, so a non-zero code is settled with `sc.exe query
  CompassIndexService`: 1060 (no such service) goes on, anything else stops
  the setup. A failure of the flag itself is 3
  (`EXIT_PREPARE_FAILED`), and that or any other code stops the setup with a
  message before a file is replaced. The upgrade branch of the uninstall
  hook does the same. An update through the launcher (`/UPDATE`) never runs
  the old uninstaller. Launchers of other users are ended and not
  restarted: `/R` restarts only the updating user's;
- a file that cannot be replaced, which another program holds open (a
  terminal running `compass.exe`, a scan), stops the installation
  (`AllowSkipFiles off`, for every file the template copies). NSIS's default
  offered Ignore and chose it in a silent setup: the old file stayed, the
  setup exited 0 and the entry recorded the new version (#91, VM
  2026-11-24). Now the question is Retry or Cancel, a silent setup cancels
  and exits with code 2, and the new version is recorded in neither
  `DisplayVersion` nor `CompassVersion` (which keeps the earlier version, or
  what PREINSTALL seeded);
- if the installation fails after that (`.onInstFailed`), the service is
  started again, and in an update started by the launcher (`/UPDATE`), which
  has exited, so is the launcher. It is started through `explorer.exe`, so it
  runs as the desktop user and not elevated, and shows its window, since no
  argument can be passed that way: the template's `RunAsUser` cannot be
  called from the hooks, which are included before its plugins are
  registered. NSIS has no rollback: the files copied before the failure stay,
  and the entry's `CompassVersion` keeps the earlier version (the launcher
  then offers the update again, [the launcher's Rust modules](../compass-ui.md#rust-modules));
- after, `--installer-setup`; on failure the setup stops with a message.
  Once it succeeded, the hook writes `CompassVersion` with the setup's
  version into the Installed apps entry: the version installed completely.
  The template's `DisplayVersion` is written earlier, once the files are
  copied, so it says nothing about the service step. An existing
  installation without the marker (one made before it, or by `compass
  service install`) gets it in PREINSTALL, before any file is copied: its
  `DisplayVersion`, or `0.0.0`; a first installation gets none until it
  succeeds;
- before uninstalling, `--installer-remove`, with `--purge` when "Delete the
  application data" is ticked; on failure nothing is uninstalled. When a
  newer setup's reinstall page runs the installed uninstaller ("Uninstall
  before installing"), the setup has set `COMPASS_SETUP_UPGRADE` in its
  environment (`MUI_CUSTOMFUNCTION_GUIINIT`), which the uninstaller
  inherits, and the hook only stops the service: the registration, the data,
  the `PATH` entry and the users' startup entries stay for the new version.
  Tauri's own `/UPDATE` mode is treated the same way.

The three programs share the workspace's version
(`[workspace.package]`), which `tauri.conf.json` takes from Cargo. The
`Release` workflow builds the setup on a `v*` tag, checks that the tag names
that version, and publishes it, unsigned, as a GitHub Release. Anyone who
can push a tag chooses its name, and a ref name may hold quotes and `;`, so
no step pastes `github.ref_name` into a script: `release-tag.ps1` reads
`GITHUB_REF_NAME` in its own step, before the secrets are in reach, accepts
only `v` and a semantic version without build metadata (nothing uses it, and
SemVer gives two versions differing only in it the same precedence), and passes the tag, the
version and whether it is a pre-release on through `GITHUB_ENV`; its
pattern admits no line break, so it cannot add other variables. Build
provenance is attested once the repository is public. The setup is also
signed for the launcher's updater (`build-installer.ps1 -UpdaterArtifacts`,
which merges `tauri.updater.conf.json`, with the release job's secrets
`TAURI_SIGNING_PRIVATE_KEY` and `_PASSWORD`); `update-feed.ps1` writes
`latest.json` (version, notes, date, and for `windows-x86_64` the
signature and the release's download URL); an ignored test of `update.rs`
checks that feed against the public key in `tauri.conf.json` before
anything is published; and the release carries the setup, its `.sig` and
`latest.json`. A version with a suffix (`1.1.0-beta.1`) is published as a
pre-release, which `releases/latest` never names, so installed copies are
not offered it. The updater is the normal upgrade path from 1.0.0 on, so
the `--installer-*` flags of each released version must keep
working with every later setup. CI and the `Release` workflow check that
against the latest published release before a setup is published
(`upgrade-test.ps1`, [DEVELOPMENT.md](../../../DEVELOPMENT.md#testing-the-setup-program)).

**`path_env.rs`** edits the machine `PATH` value under
`HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Environment`. It
reads and writes the raw value, keeping its type (`REG_EXPAND_SZ`) and
unexpanded entries such as `%SystemRoot%`; refuses to rewrite a value that is
not valid Unicode; and compares entries after expanding `%NAME%` references,
ignoring case, quotes and trailing separators, so an existing
`%ProgramFiles%\Compass` counts and nothing is added twice. Removal keeps every
other entry, empty ones included. A change is announced with a
`WM_SETTINGCHANGE` broadcast, so Explorer, and terminals started from it
afterwards, pick it up. Terminals already open, and services (including an
SSH server and its sessions), keep the environment they started with, until
they restart or the machine reboots. A failure to edit `PATH` is reported as a
message and does not fail the install or purge.

**`startup.rs`** owns the launcher's start-at-login entry, and is public
(`compass_service::startup`) because the launcher writes it. The entry is one
value, named after the launcher's identifier `dev.compass.launcher` (never
another program's "Compass"), in a user's
`Software\Microsoft\Windows\CurrentVersion\Run`, with the quoted executable
and `--hidden`. `sync_current_user` writes it under `HKCU` only, even for an
elevated launcher, so there is never a machine-wide autostart and each user
keeps their own choice; it rewrites the value only when it differs (a moved
executable), and never touches `StartupApproved\Run`, where Task Manager and
Settings record that the user switched the entry off. Turning `autostart` off
removes both values. `remove_for_loaded_users` walks the hives under
`HKEY_USERS` (signed-in users, and accounts a service holds loaded), skipping
the `_Classes` hives, and removes the entry only where its command starts the
executable being removed (compared as path identities). Profiles that are not
loaded are never loaded or edited (user decision, 2026-11-22): their entry is
left pointing at a missing program. `tauri-plugin-autostart` was replaced by
this module because its `Dynamic` mode writes `HKLM` whenever the launcher
runs elevated, writes the path unquoted, and re-enables an entry switched off
in Task Manager at every start.

**`running.rs`** ends the processes whose image is a given executable
(`end_running`): a process snapshot gives the candidates by file name, the
full image path (`QueryFullProcessImageNameW`) confirms each one, and it is
terminated and waited for (5 s). Ending another user's process needs
administrator rights, which every management command has. The processes are
ended rather than asked to close: the Restart Manager's polite shutdown took
about 30 s for a console program before it gave up, and the launcher keeps
nothing in memory that a removal or an upgrade needs.

Part of [compass-service](README.md); back to the overview: [ARCHITECTURE.md](../../ARCHITECTURE.md)
