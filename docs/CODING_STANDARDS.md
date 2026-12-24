# Coding standards

The conventions every change to Compass follows, for contributors and coding
agents alike. They describe how the existing code is written; where this
document and a well-established local pattern disagree, follow the pattern and
fix this document.

These are judgement calls, not dogma. A reviewer may ask you to justify a
departure, not forbid it.

Related: [DEVELOPMENT.md](../DEVELOPMENT.md) (tools, builds, checks),
[ARCHITECTURE.md](ARCHITECTURE.md) (design and invariants),
[CONTRIBUTING.md](../CONTRIBUTING.md) (issues, branches, commits, pull
requests).

## 1. General principles

- **Readable first.** Prefer the simplest code that is correct and fast
  enough. Clever code needs a measured reason, recorded in the crate's
  document.
- **One responsibility per module.** The service's modules show the
  shape: one file per concern (`journal`, `scope`, `persistence`, ...). Put new
  code where its responsibility already lives; create a module when no
  existing one fits, not to avoid reading the code.
- **Explicit data flow.** Pass what a function needs as arguments and return
  what it produces. Avoid hidden global state; the few process-wide singletons
  (the log, the page's store) are deliberate.
- **Names say what, not how.** Types and functions are named after the domain
  (`Delta`, `place_file`, `needs_reconciliation`), not their mechanics.
- **DRY without premature abstraction.** Share code once a second real use
  needs it and both uses mean the same thing. Two similar lines are cheaper
  than a wrong abstraction.
- **Size and nesting.** No hard limits, but a function that needs a scroll to
  read, or more than three levels of nesting, usually wants an early return,
  a helper or a smaller type.
- **Dependencies are a cost.** Add one only when it saves real work, say why in
  a comment beside it in `Cargo.toml`, and prefer a version the workspace
  already builds (Tauri's tree pins many). Page dependencies are pinned to
  exact versions in `ui/package.json`.
- **Consistency beats preference.** Match the surrounding code's error
  handling, naming, test style and comment tone.
- **Keep the change focused.** Do not mix refactors, formatting sweeps or
  drive-by renames into a behaviour change.

## 2. Rust

### Formatting and lints

`cargo fmt` defines formatting, and `cargo clippy --workspace --all-targets --
-D warnings` must pass. Silence a lint with `#[allow(...)]` only at the
narrowest scope, with a comment saying why the lint is wrong there.

### Ownership and data

- Borrow by default; take ownership when the callee stores the value. Do not
  `clone()` to satisfy the borrow checker without asking whether the data
  should move or be borrowed instead.
- Hot paths (matching, ranking, index updates) avoid per-item allocation: the
  index rebuilds a path string only for returned records, and ranking walks
  ancestors without building paths. Keep it that way.
- Unknown values are `Option::None`, never a sentinel such as zero.

### Errors

- Fallible functions return `anyhow::Result`. Add context that names what was
  being attempted and on what (`.with_context(|| format!("opening {path}"))`),
  so the final message reads as a sentence.
- Use `bail!` for refused input, and keep the CLI's documented
  [exit codes](CLI.md#output-and-exit-codes).
- Do not swallow errors. Either handle them (a vanished file during a scan is
  a silent removal by design) or report them through the state's conditions,
  the log, or the launcher's notification.
- Messages shown to people are complete sentences without debugging noise.

### Panics

- No `unwrap()` or `expect()` on data from outside the process: the file
  system, the journal, the pipe, configuration or user input.
- `expect("why this cannot fail")` is fine for true invariants; the message
  states the invariant. Tests may unwrap freely.
- The service must keep running through any per-file or per-request failure.
  Fatal conditions exit with a service-specific code so that SCM recovery
  restarts it; they do not panic.

### `unsafe` and FFI

- `unsafe` belongs to the Win32 boundary in `compass-windows`, the service's
  `windows/` modules and `compass-ui`. Keep each block as small as the call it
  wraps, and wrap raw handles in owning types that close them on drop.
- Give every new `unsafe` block a `// SAFETY:` comment stating why its
  preconditions hold.
- Prefer `windows-sys` / `windows` definitions. A constant written by hand is
  checked against the SDK headers and pinned in a unit test (as
  `fsctl_codes_match_the_windows_sdk` does).

### Platform boundaries

- `compass-core` has no Windows API and must build and test on Linux.
- `compass-log`, `compass-windows`, `compass-service` and `compass-cli` also
  build and pass their tests on Linux.
- Windows-only code sits behind `cfg(windows)`. The non-Windows build still
  compiles: the launcher's stub binary answers "unsupported", and the service
  has its own `linux/`, whose `mod.rs` refuses what does not exist there yet.
  Tauri dependencies are Windows-only.
- Keep logic that needs neither Win32 nor Linux's own calls out of the
  service's `windows/` and `linux/`, so that it is written once and tested on
  both. The portable modules call `compass-windows` for walks, volumes and
  journals, and `crate::platform` for what is in the service's own two folders
  ([the platform module](architecture/compass-service/README.md#the-platform-module)).
- A test only Windows can run is `#[cfg(windows)]`, with the reason visible
  from its name or module, or in a few words beside the attribute.

### Concurrency

- Take locks in one order: the service's `State`, then the index
  (`IndexCell`), never the reverse.
- Hold a lock for as short a time as possible. Build large structures (a new
  index, a batch) outside the lock and swap them in under it; never read the
  file system or the pipe while holding the index lock.
- Long-running work (scans, enumeration, journal draining) checks the stop
  flag so shutdown stays prompt.
- Prefer one owner per piece of state and message passing between threads over
  shared mutable state.

### API design and visibility

- Make items as private as possible; `pub(crate)` before `pub`. A crate's
  public surface is what other crates actually use.
- Types enforce invariants: `State` fields are private and every transition is
  a method.
- Wire types (`SearchRequest`, `Response`, `Status`, the pipe protocol) are a
  compatibility contract: new fields are optional or `#[serde(default)]` with
  a default that changes nothing.

## 3. TypeScript and React (`ui/`)

- **Strict types.** `tsconfig.json` is `strict`; keep it so. Do not use `any`;
  use `unknown` and narrow, or describe the shape in a type. The types of
  what Rust sends to the page are generated from Rust into
  `src/bindings.ts`; change the Rust type and regenerate, never the file
  ([DEVELOPMENT.md §8](../DEVELOPMENT.md#8-checklists-for-common-changes)).
- **State transitions are pure.** The page's behaviour is `src/search.ts`, a
  function from (state, event) to (state, effects), with no React, Tauri or
  DOM import. `store.ts` runs the effects; components read the store with
  `useSyncExternalStore` and send events with `dispatch`. New behaviour goes
  into this machine, with a scenario in `scripts/check-search.ts`, not into a
  component's local state.
- **Components render.** Keep them small and focused on markup and event
  wiring. Local state is for purely visual concerns (hover, a re-render
  tick); anything that affects what a search shows belongs in the store.
- **No duplicated state.** Derive values from the store instead of copying
  them into component state.
- **Styling.** Tailwind utilities with the theme's tokens (`theme.css`: colours
  for both themes, sizes such as the bar, row and footer heights). Do not
  hard-code colours or sizes that have a token. Sizes shared with Rust
  (`layout.rs`) change in both places.
- **Talk to Rust only through `api.ts`**, with the capabilities already
  granted. Do not widen the Tauri capability or the CSP without a reason
  recorded in the pull request.

## 4. Testing and reliability

- **A bug fix comes with a regression test** that fails without the fix,
  unless that is impractical (a race in the real window, for instance); say so
  in the pull request.
- **Unit tests are a child module of the code they test**, so they keep
  access to its private items through `use super::*`. The module is always
  a file of its own, declared `#[cfg(test)] mod tests;`, never inline:
  `foo.rs` keeps its tests in `foo/tests.rs`, and `lib.rs`, `main.rs` and
  `mod.rs` in `tests.rs` beside them. Tests that use only a crate's public API
  go in its `tests/` directory. Shared fixtures are in the
  `test_support.rs` modules. Page logic is tested through `check-search.ts`,
  `check-settings.ts`, `check-index.ts` and `check-icons.ts`.
- **Test behaviour, not structure.** Assert on results, state and replies, not
  on private fields or call sequences, so refactoring does not break tests.
- **Cover the edges:** empty input, Unicode and case-folding, very long paths,
  hard links, files that vanish mid-operation, timeouts, a service that is
  down or never replies.
- **Tests are hermetic.** Create everything under a temporary directory,
  clean it up, use unique pipe names and sockets, and do not depend on the time zone,
  locale or existing files. Tests do not open programs, Explorer windows or
  the clipboard, and never inject keystrokes. Anything needing elevation, a
  real volume or a desktop is `#[ignore]`d and documented in
  [DEVELOPMENT.md](../DEVELOPMENT.md#ignored-manual-tests).
- **Differential tests stay green.** Where a fast path has a reference
  implementation (ranking against a full score-and-sort), keep comparing them.
- **Performance claims need numbers.** A change made for speed or memory is
  measured before and after, back to back on the same machine, and recorded in
  [BENCHMARKS.md](BENCHMARKS.md) when the numbers are worth keeping.

## 5. Comments and documentation

Most of the code is read and written by agents, and every comment fills
their context. The code explains itself; the documents explain the design.

- **Names and structure first.** Say what a value or a step is with a name:
  a variable, a constant, a small function, a type. Reach for a comment only
  when no name can carry it.
- **Comments are the exception.** Only three kinds stay in the code:
  - `// SAFETY:` on every `unsafe` block, stating why its preconditions hold;
  - the short reason beside an `#[allow(...)]`;
  - rarely, one line (two at most) of why, where the code would otherwise
    look wrong or removable: a workaround for an OS or library quirk, an
    order that matters, an error ignored on purpose, a value that must match
    something outside the code.
  No doc comments (`///`, `//!`, `/** */`), no restating what the code does,
  no issue numbers or section references, no commented-out code, no change
  logs (git has the history).
- **The why goes to the documents.** Design, data structures, invariants,
  trade-offs, user decisions and the bugs a piece of code prevents are
  described once, in [ARCHITECTURE.md](ARCHITECTURE.md) (the overview and the
  cross-crate parts) or the crate's document under
  [`architecture/`](architecture/) (one per crate, and per subsystem of the
  service), next to the module they concern and naming the items
  (`Type::method`) so a reader can find them.
- **Keep documents true.** A change to behaviour or design updates the
  affected [user documentation](../README.md#documentation), ARCHITECTURE.md or the
  crate's document (how it works) and, when a rule for agents changes,
  [AGENTS.md](../AGENTS.md), in the same pull request.
- **No generated boilerplate** and no tool directives beyond the ones the
  tools need (`/// <reference ...>`, `@ts-expect-error` with its reason).
- **Encoding.** Source files are UTF-8 without a BOM. Write non-ASCII
  characters in Rust literals as `\u{...}` escapes; files have been damaged by
  re-encoding before (look for `Ã`, `Â`, `â€` after editing).
