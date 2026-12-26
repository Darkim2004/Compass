# `compass-service`: IPC

One client connection carries one request and its reply
([`protocol.rs`](README.md#crate-root-and-portable-modules)), over a named pipe
on Windows and a Unix socket on Linux. What does not touch either is written
once, in `exchange.rs` (the client's half) and `serving.rs` (the server's);
`windows/` and `linux/` each keep the connection, its deadlines and who is let
in.

## The shared halves

**`exchange.rs`**:

- `Limit` is how long a request may take: `Idle`, how long each operation may
  stall, or `Total`, one deadline for all of them. `request` allows each
  operation 30 s (`DEFAULT_REPLY_TIMEOUT`; a reply is sent only once its search
  has run, so this also bounds the slowest search, and listing all 510k entries
  of the test VM took about 1.5 s), with no bound on the request as a whole,
  since a large listing may take a while and nobody is typing.
  `request_with_timeout` (the launcher) is one total deadline shared by
  connecting and every operation, so an old request cannot hold the newest back
  for long. `CONNECT_PATIENCE` (5 s) bounds connecting under either.
- `converse` sends the request over a connected stream and reads the reply
  frames; a reply completed after the deadline is rejected. The stream itself
  keeps the limit during each read and write, and checks it before each one, so
  buffered data is not read past it either.
- `not_replying` turns a timeout into `NoReply`, which names the limit.

**`serving.rs`**:

- `serve_client` reads one request and answers it:
  - `Search` and `Status` take the state read lock; for an account that may not see everything (`Limited`, on Linux) the way to
    each root is read first, with the state unlocked, since a file system above a root may not answer, and the reply is made for that
    `Viewer` ([state](state.md));
  - `Rebuild` first asks `may_rebuild`, a closure of the platform's, then sends
    `ScanTrigger::Full` to the scanner and replies `Ack`. It is a closure and
    not an answer known beforehand because Windows can tell who the client is
    only after reading from the pipe.
- `ListenerReports` keeps a failing listener from filling the log. It holds one
  `Recurring` per operation (creating a pipe instance when none waits, creating
  the next instance while one waits, accepting a client, starting a client
  handler; the first two only on Windows) and logs a failure of an operation (a
  warning) only when it is new or its text changes, and, when that operation
  succeeds again, one info line that it works again. A success of one operation
  never clears another's failure, so a lasting failure writes one line, not one
  every 1.6 s.
- `listener_backoff` waits before a retry: 50 ms doubling up to about 1.6 s.

A platform gives a `Listener`, which the host drives ([host lifecycle](host.md)):
`open(foreground)`, `serve` (the accept loop, until the stop flag) and `wake`,
which ends a wait for a client so the loop sees the flag.

## Windows: the named pipe

**`windows/client.rs`**:

- `request` uses `pipe_name_from_env()`, which is the fixed
  `\\.\pipe\Compass.Index.v1` unless `COMPASS_PIPE_NAME` overrides it.
- `open_pipe_client` opens the pipe with `SECURITY_SQOS_PRESENT |
  SECURITY_IDENTIFICATION`: the server may learn *who* the client is, but can
  never act as the client. When every pipe instance is busy it waits with
  `WaitNamedPipeW`, up to 5 s, and never past a total deadline.
- `exchange` opens the pipe with `FILE_FLAG_OVERLAPPED`, verifies the server's
  identity (`verify_server_owner`) before anything is sent, and converses
  through `TimedPipe`, whose every read and write is cancelled when its `Limit`
  (one for receiving, one for sending, which the server sets apart) runs out, so a service that accepts and never replies gives an error instead
  of a hung client. A timed-out operation is cancelled (`CancelIoEx`) and its
  completion awaited before the buffer and `OVERLAPPED` are released, since it
  may have finished in the meantime. A read that fails with a broken pipe is
  the end of the data.
- `connect_wakeup_pipe` connects and disconnects at once, waking a listener
  blocked in `ConnectNamedPipe` so it sees the stop flag.
- The client never calls `SetNamedPipeHandleState`: the pipe ACL grants
  clients only read and write data, and the call failed with `Access is
  denied`, taking every query down with it.

**`windows/server.rs`**:

- `Listener::open` creates the first instance, so a host whose pipe is already
  served stops before its scanner starts; `serve` takes that instance as the one
  to wait on. A client can connect to it while the scanner is starting and then
  waits for its answer. It is the only instance until `serve` runs, so a second
  client finds the pipe busy during a start that takes long.
- `pipe_server` loops: wait for a client on the waiting instance, create the
  next instance, then hand the connection to a new `compass-pipe-client`
  thread (or drop it, when the client left before the wait), repeat. The next
  instance exists before the current one is handed over or dropped, so the
  pipe name never disappears: a client that finds every instance busy waits
  instead of failing with "file not found", and no other process can take the
  name in between. The *first* instance is created with
  `FILE_FLAG_FIRST_PIPE_INSTANCE`. If another process already owns the name,
  that call fails and the host stops: this is the protection against
  pipe-name squatting. Later failures (including `ERROR_NO_DATA`, a client
  that left before the wait started) are retried with backoff, so one bad
  connection never ends IPC for the life of the process; a failure to create a
  later instance backs off and retries.
- The instances are opened for overlapped I/O, so that a client can be given up on.
  `accept_client` still waits without a limit, until a client or
  `connect_wakeup_pipe` comes. `answer` then serves it through the client's own
  `TimedPipe`: 30 s in all to send its request and 30 s to take each frame of the
  reply (`CLIENT_PATIENCE`, the same on Linux), so one that is suspended does not
  hold a thread, an instance and a reply in memory for ever.
- `create_pipe` builds the instance with an explicit ACL ([§7](../../ARCHITECTURE.md#7-security-model)), byte mode,
  64 KiB buffers and `PIPE_REJECT_REMOTE_CLIENTS`. The ACL gives SYSTEM,
  Administrators and the owner full access and Authenticated Users only read
  and write of the pipe data (`0x0012008b`, no instance creation): every
  local account may query, and rebuild is limited to administrators by
  checking the caller's token, not by the ACL. The owner keeps full access
  because a foreground host, running as the user, must create the later
  instances as the object owner.

**`windows/security.rs`**:

- `LocalMemory<T>` frees Windows-allocated memory on drop, and
  `security_descriptor(sddl)` turns an SDDL string into a descriptor.
- `ObjectOwner` reads a kernel object's owner SID; `verify_server_owner`
  accepts only SYSTEM or Administrators (or, with a pipe-name override, the
  current user, because foreground hosts run as that user). `ObjectOwner`
  keeps the descriptor alive for as long as its `sid`, which points into it.
- `is_administrator` checks the calling thread's token (the one it
  impersonates, otherwise the process's) for Administrators membership with
  `CheckTokenMembership`. An administrator's filtered UAC token, as in a
  terminal not run as administrator, holds the group only to deny access, so
  it is not counted. `client_is_administrator` briefly identifies as the pipe
  client (the connection is at identification level, enough for this check),
  runs it, and reverts.
- `protect_directory` applies a protected (non-inherited) DACL to a directory.

## Linux: the Unix socket

**`linux/endpoint.rs`** decides where the socket is.

- The service's is `/run/compass/compass.sock`. Its folder, which systemd makes and
  gives to the service's account, is open to everyone (0755): in a folder an outsider cannot enter, a service that is
  not running would look like one that refuses.
- A foreground host's is `$XDG_RUNTIME_DIR/compass.sock`, only if that folder
  belongs to the effective user. `su` keeps the caller's variable: without the
  check a member of the group would be refused by the other user's folder and
  never reach the service, and a host started as root would leave a lock file
  of root's there, which stops the user's own host.
- `COMPASS_SOCKET`, an absolute path, replaces both for a foreground host and
  for clients. The service ignores it. A client that means the service has to name it
  by exactly the path above: by another, such as `/var/run/compass/compass.sock`, it
  takes it for a foreground host's, and refuses it.
- With no usable folder and no override the host stops and says to set
  `COMPASS_SOCKET`. There is no fallback in `/tmp`, where another account could
  take the name first.
- A client without the override tries the user's own host, then the service
  (user decision 2026-12-24), and goes on only when the first is not running.
- `choose` is a pure function of the two variables and of the folder's owner,
  so its tests set no environment variables.

**`linux/client.rs`**:

- `connect` makes the socket first and sets its write timeout, because that
  also bounds `connect`, which on Linux waits without limit while the
  listener's queue is full.
- A missing socket (`ENOENT`) and one nobody listens on (`ECONNREFUSED`, a file
  left by a host that was killed) both mean "the Compass service is not
  running".
- `verify_server` reads the account of the process that listens (`SO_PEERCRED`)
  before the request is sent, and accepts root, or the one account that a host there
  should have (`host_of`): on the service's socket the owner of its folder, elsewhere the
  user's own. `/run` is root's, so only root can have given `/run/compass` to an account;
  asking for `_compass` by name would put a name service in the way of every search, and
  fail with a unit that was given another `User=`. The socket file's owner is not asked: it
  says who made the file, not who listens.

**`linux/stream.rs`**: `TimedSocket` asks its `Limit` what is left before each
read and write and sets that as the socket's timeout, so many small reads
cannot stretch a total budget. It passes at most 32 KiB to the kernel at a
time: the timeout of a write applies to each buffer the kernel fills, not to
the call. `account_of` reads who connected: the user and the group (`SO_PEERCRED`) and the other
groups (`SO_PEERGROUPS`, by hand, since neither `nix` nor `rustix` has it), as they were at `connect`. A buffer took about 36 KiB when measured, and a write of 64 KiB with
a timeout of 0.5 s returned after 1.03 s. It has a limit for receiving and one
for sending, which the server sets apart.

**`linux/server.rs`**:

- `Listener::claim` makes one host own the path, in this order:
  1. It takes a lock (`flock`) on `<socket>.lock`, or refuses because another
     host serves the path. The kernel releases the lock when the process dies,
     however it dies.
  2. With the lock held, it looks at the path. Nothing there: it goes on. A
     socket: it connects once, and removes the file only if the connection is
     refused, which means nobody listens. Anything else is refused and left
     alone, so a mistyped `COMPASS_SOCKET` deletes neither a file nor the live
     socket of another program.
  3. It binds, sets the mode, and only then listens. Until it
     listens every connection is refused, so there is no moment at which the
     mode the umask gave the file matters (`UnixListener::bind` listens at
     once).

  Connecting to tell whether a socket is stale, without the lock, is a race:
  two hosts find the same stale file and the second removes the first one's
  live socket. A socket in the abstract namespace leaves no file, but has no
  permissions either.
- Neither file is removed when the host stops. A stale socket is harmless, and
  removing it by its path could take the socket of a host that started after
  the folder was made again. The lock file stays because a host could otherwise
  hold the old one while another locks a new one. If somebody deletes it by
  hand under a running host, the next host locks a new file, finds the first
  one listening and refuses.
- The lock lives as long as the `Listener`, which the host drops after the
  scanner has ended, so it covers the store during a slow stop as well.
- `Access` is who may connect, which the kernel decides by the socket's mode:
  0600 for a foreground host, 0666 for the service.
- **Who sees everything**: root, and whoever has the group of the process among its groups. That is
  `compass`, which the unit sets, so the server looks up no name. Any other client is a `Guest`, and gets what it could see
  itself ([what an account may see](../compass-core.md#what-an-account-may-see)). A client whose account cannot be read is
  turned away. A foreground host's clients are its own user and root, and see everything.
- **At most 32 guests at a time** (`MOST_GUESTS`): each holds a descriptor and a thread, and whoever may connect could
  otherwise take every descriptor of the service (1,024), which the scanner needs too. One more is closed at once.
  root and the group are not counted. So few because each may also have a reply waiting that is as large as the whole index, some 100 MB.
  Guests can still keep each other out for the 30 s below, and one can slow all others down with searches that take
  [as long as they may](../compass-core.md#how-long-a-search-may-take): known limits.
- **`linux/reach.rs`** reads what leads to each root, for each request of a guest, and keeps nothing: these folders may be in no
  index (`/run/media/USER` is on a tmpfs), so nothing would tell of a change. A link among them leads nowhere.
- `may_rebuild` admits root, and in the foreground also the user who started the host.
  The service's own account may not. (Compass's own
  client, run as root, never asks another user's host: it refuses it as untrusted.)
- A client has 30 s in all to send its request and 30 s without progress while
  it takes the reply, so one that is suspended does not hold a thread and a
  reply in memory for ever.
- `wake` shuts the listening socket down: `accept` then fails at once, also when
  it is called later. Connecting to oneself, as on Windows, fails when the
  socket's file is gone, as after a logout that removes `/run/user/<uid>`, and
  the host would never stop. Clients already queued are still handed out first,
  so the loop checks the stop flag after each `accept`.

Part of [compass-service](README.md); back to the overview: [ARCHITECTURE.md](../../ARCHITECTURE.md)
