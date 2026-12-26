# `compass-cli`: the `compass` command

`crates/compass-cli/src/main.rs` handles a few reserved first words before
Clap parsing:

| Command | Action |
| --- | --- |
| `compass service install [--no-start]\|start\|stop\|uninstall [--purge]` | `parse_service_command`, then `compass_service::manage_service`, printing any messages it returns (needs an administrator terminal). |
| `compass status` | `Request::Status`; the `Status` itself is printed as pretty JSON (not the `Reply` that carries it), with `indexing` and `conditions` ([§5.1](../ARCHITECTURE.md#51-conditions)). Meanwhile `update_check.rs` reads the update feed (`compass_service::release::feed_url`, with `ureq` and the Windows certificate store) on a thread, for at most 2 s in all; a newer, non-pre-release version adds an `update.available` info condition (user decision, 2026-11-24: the CLI tells, the launcher installs). A failed or late check adds nothing, and `COMPASS_NO_UPDATE_CHECK` skips it. Outside Windows nothing is asked (`HAS_RELEASES`): the feed and its page are those of the Windows setup program. |
| `compass index rebuild` | `Request::Rebuild` (the service checks for administrator rights); on `Ack`, one line saying the rebuild started. |
| `compass search <query> …` | Search for a name that collides with a reserved word, such as `status`. |
| anything else | A search. |

Output is one path per line, with `\n`, `\r` and ESC escaped so a hostile
filename cannot inject terminal control sequences. With `--print0`, paths are
NUL-separated and unescaped; with `--json`, the whole `Response` is printed,
its `conditions` (severity, code, message, path, count) included, which is how
a script reads them without parsing a message. A closed stdout (for example
`| Select-Object -First 5`) is not an error. Every reply first goes
through `settle_search` or `settle_status`, which take out a drive recognised
as Google's ([drives](compass-service/drives.md)). Warning messages go to stderr as
`compass: <message>`, one per entry of `warnings`, whatever the severity of the
condition behind them. A scan that is running is no condition, so for a reply that is
`indexing` without one that says so (`index.loading`, `index.replaying`,
`index.metadata_pending`) `write_warnings` adds a line of its own (issue #277), with
`--json` too, like every warning. The exit code is `3` whenever the response is
incomplete, even if there are matches, because the results may be missing
entries; text output and exit codes did not change with conditions.

**Names that are not Unicode** ([their text](compass-core.md#names-that-are-not-unicode-nativers)).
Every argument goes through `native::typed` before clap, which would refuse one that is not
Unicode; `absolute_folder` works on the native path and gives back text. The lines and the
messages show U+FFFD (`native::shown`), on a terminal and in a pipe (user decision 2026-12-25). `--print0` writes the name itself: its bytes on Linux,
and on Windows `as_encoded_bytes`, which is UTF-8 with three bytes for an unpaired surrogate.
The standard library does not promise that form, so a test pins it. On a terminal `--print0`
writes the readable form, since a Windows console refuses invalid UTF-8 with an error, which
would cut the output. `--json` keeps the text (user decision 2026-12-25), so that a path can be copied from it into
`--under` or `config.json`.

`--type` takes extensions (`--ext` is an alias) and `--kind` takes
`file|dir|any`, `folder` or a category. They were renamed on 2026-11-14
(`--ext` became `--type`, `--type` became `--kind`); the wire fields
`extensions` and `kind` did not change, and an old kind value given to
`--type` is refused with a hint.

Since 2026-11-19 (issue #34) the CLI's defaults are the launcher's: ranked,
and fuzzy where `input::fuzzy_by_default` says it applies. `--no-rank` and
`--no-fuzzy` turn them off; `--rank` and `--fuzzy` are still accepted, and a
switch with its opposite is refused, as clap refuses any option given twice.
The request's own defaults (`rank` and `fuzzy` false) did not change, so the
protocol did not. `search_request` builds and validates the request with
the shared values resolved. When `--kind`'s category and `--type` share no
extension, it sends nothing: the CLI prints an empty, complete reply with the
`query.extensions_excluded` condition and exits 1. The launcher's names
`--in`, `--case` and `--attributes` are aliases.

Since 2026-12-19 (issue #27) the query is every positional argument, joined
with single spaces (none gives no query, one empty argument an empty one,
so `--exact ""` still looks up an empty name), and `multi_word` is set
unless `--no-multi-word` is given; the request's own default stays
`false`. Before, a second positional argument was a usage error. The
reserved-word dispatch is unchanged: `compass status report` is still the
status usage error, and `compass search status report` searches.

`--under` is made absolute by `absolute_folder`. `std::path::absolute` drops the
dots and spaces names end in, which are part of the names in the index (issue
#245), so a path with such a name is put together here: the standard library
gives only its start (a drive, a share, the current folder), and the names are
appended as typed. So is a path with `..` in it, which the standard library
resolves on Windows only and no indexed path holds. It is resolved in the text:
a walk never follows a link, so the folder a link leads to may not be indexed.
Any other path is the standard library's, a device name (`nul`) included. A typed value is taken as it is, with no look at the disk to
guess what was meant, as the launcher's `:in` does.

Back to the overview: [ARCHITECTURE.md](../ARCHITECTURE.md)
