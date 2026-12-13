# `compass-service`: IPC

**`client.rs`**:

- `request` uses `pipe_name_from_env()`, which is the fixed
  `\\.\pipe\Compass.Index.v1` unless `COMPASS_PIPE_NAME` overrides it.
- `open_pipe_client` opens the pipe with `SECURITY_SQOS_PRESENT |
  SECURITY_IDENTIFICATION`: the server may learn *who* the client is, but can
  never act as the client. When every pipe instance is busy it waits with
  `WaitNamedPipeW`, up to 5 s.
- `request_on` verifies the server's identity (`verify_server_owner`), writes
  the request and reads the reply frames. It opens the pipe with
  `FILE_FLAG_OVERLAPPED` and goes through `TimedPipe`, whose every read and
  write is cancelled when its `Limit` runs out, so a service that accepts and
  never replies gives an error instead of a hung client. `request` allows
  each operation to stall 30 s (`DEFAULT_REPLY_TIMEOUT`; a reply is sent only
  once its search has run, so this also bounds the slowest search, and listing
  all 510k entries of the test VM took about 1.5 s), with no bound on the
  request as a whole, since a large listing may take a while and nobody is
  typing. `request_with_timeout` (the launcher) is one total deadline shared
  by the wait for a free instance and every operation, so an old request
  cannot hold the newest back for long. Each operation first checks it
  (`Limit::expired`), so buffered data is not read past it, and a reply
  completed after it is rejected. A timed-out operation is cancelled
  (`CancelIoEx`) and its completion awaited before the buffer and `OVERLAPPED`
  are released, since it may have finished in the meantime. A read that fails
  with a broken pipe is the end of the data.
- `connect_wakeup_pipe` connects and disconnects at once, waking a listener
  blocked in `ConnectNamedPipe` so it sees the stop flag.
- The client never calls `SetNamedPipeHandleState`: the pipe ACL grants
  clients only read and write data, and the call failed with `Access is
  denied`, taking every query down with it.

**`server.rs`**:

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
  that left before the wait started) are retried with backoff (50 ms
  doubling up to about 1.6 s), so one bad connection never ends IPC for the
  life of the process; a failure to create a later instance backs off and
  retries. The log is not written at each retry: `ListenerReports` keeps one
  `Recurring` per operation (creating an instance when none waits, creating
  the next instance while one waits, accepting a client, starting a client
  handler) and logs a failure of an operation (a warning)
  only when it is new or its text changes, and, when that operation succeeds
  again, one info line that it works again. A success of one operation never
  clears another's failure, so a lasting failure writes one line, not one
  every 1.6 s.
- `create_pipe` builds the instance with an explicit ACL ([§7](../../ARCHITECTURE.md#7-security-model)), byte mode,
  64 KiB buffers and `PIPE_REJECT_REMOTE_CLIENTS`. The ACL gives SYSTEM,
  Administrators and the owner full access and Authenticated Users only read
  and write of the pipe data (`0x0012008b`, no instance creation): every
  local account may query, and rebuild is limited to administrators by
  checking the caller's token, not by the ACL. The owner keeps full access
  because a foreground host, running as the user, must create the later
  instances as the object owner.
- `serve_client` reads one request and answers it:
  - `Search` and `Status` take the state read lock;
  - `Rebuild` first checks that the caller is an administrator, then sends
    `ScanTrigger::Full` to the scanner and replies `Ack`.

**`security.rs`**:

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

Part of [compass-service](README.md); back to the overview: [ARCHITECTURE.md](../../ARCHITECTURE.md)
