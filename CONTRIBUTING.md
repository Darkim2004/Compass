# Contributing to Compass

Thanks for your interest in Compass! Bug reports, ideas and pull requests are
all welcome. This page explains how to take part; the technical details live
in the documents it links to.

## Getting started

1. Read the [README](README.md) to see what Compass does and how it is used.
2. Set up a machine and learn the build and test loop in
   [DEVELOPMENT.md](DEVELOPMENT.md).
3. Skim [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the part you want to
   change; it explains the design decisions you are expected to keep.
4. Follow [docs/CODING_STANDARDS.md](docs/CODING_STANDARDS.md) when writing
   code.

Planned work is tracked as GitHub issues, gathered in the project
["Compass' features"](https://github.com/users/Darkim2004/projects/2). Issues
labelled `good first issue` or `help wanted` are good places to start. If you
want to work on an issue, say so in a comment first so that nobody duplicates
the effort.

## Reporting a bug or suggesting a feature

Open an issue with one of the templates. Each one applies its label:

| Template | Label | Use it for |
| --- | --- | --- |
| Bug report | `bug` | Something that does not work as documented or expected. |
| Feature request | `enhancement` | A new capability or a change in behaviour. |
| Task | `task` | Maintenance, refactoring, documentation, CI or other project work. |

Blank issues are disabled. Before opening one, search the open **and closed**
issues and the pull requests; if something similar exists, add what you know
there instead.

The templates ask two questions. Answer them so that someone else can act on
the issue without asking you:

- **What happens now?** The current behaviour or limitation, stated
  objectively. For a bug, the observable symptoms and the conditions under
  which they appear.
- **What should happen?** The expected behaviour or outcome, specific enough
  that anyone can tell when the issue is resolved. Short acceptance criteria
  help when "done" is not obvious.

Add the Compass version or commit, the Windows version, steps to reproduce,
log excerpts (`logs\service.log`) or screenshots when they help. Also:

- Use a title that names the area and the problem, such as
  `Launcher: image thumbnails` or
  `Pipe listener can leave a moment with no instance`.
- Describe the problem and the goal; leave the implementation open unless you
  know it matters.
- Separate facts from guesses. A suspected cause is welcome, labelled as such.
- Keep logs and code to the relevant lines.
- Link related issues and pull requests.

Never put credentials, personal paths or other private data in an issue. Report
a security problem privately to the maintainer rather than in a public issue.

## Branches

Work on a branch created from an up-to-date `main`, never on `main` itself:

- for an issue, `<kind>/<issue number>`, such as `fix/6` or `feat/22`;
- otherwise `<kind>/<short-topic>`, such as `docs/plan-to-issues`.

The kind is one of `fix`, `feat`, `refactor`, `perf`, `test`, `docs`, `ci`,
`build` or `chore`.

## Commits

Compass does not use Conventional Commits prefixes. A commit subject is a
short imperative sentence that says what the change does, followed by the
issue it belongs to:

```
Rank applications above folders of the same name (#6)

Folders take their modification time from their contents, so the
recency bonus made a folder outrank the application it holds.
```

- Every commit made for an issue references it, with `(#n)` in the subject or
  a `Refs #n` line in the body.
- Describe the change, not the activity: `Retry transient directory-move
  failures in Windows tests`, not `fix tests` or `various improvements`.
- Keep the subject under about 72 characters. Add a body, wrapped at 72, when
  the reason or a trade-off is not obvious from the diff.
- Make each commit one coherent step that builds and passes its tests.

## Pull requests

Open a pull request from your branch to `main`; the
[template](.github/PULL_REQUEST_TEMPLATE.md) gives the structure. Open it as a
draft while it is not ready for review.

- **What changed and why?** The purpose and the decisions a reviewer needs to
  understand. The diff already lists the files; do not repeat it.
- **How was it tested?** The checks you actually ran and their results, and
  any manual checks. If something could not be tested, say so.
- **Related issues.** `Fixes #n` only when the pull request resolves the whole
  issue (merging then closes it). Otherwise write `Refs #n` and list what is
  left.
- Mention breaking changes, risks and known limitations. Add screenshots for
  visible launcher changes.
- Keep a pull request to one topic; split unrelated changes.

Write for a reviewer who has not seen your work: precise and short, with no
promotional wording or claims you did not verify.

## Review and quality expectations

A pull request is ready to merge when:

- CI passes (see [DEVELOPMENT.md](DEVELOPMENT.md#3-the-everyday-loop) for what
  it runs and what to run locally);
- the code follows the [coding standards](docs/CODING_STANDARDS.md), and new
  behaviour or a fixed bug is covered by tests;
- the same pull request updates the affected user documentation linked from
  the [README](README.md#documentation) and the affected design documentation
  linked from [ARCHITECTURE.md](docs/ARCHITECTURE.md);
- changes to journal replay, persistence or the index's file-ID operations
  include the resume-against-rebuild comparison described in
  [DEVELOPMENT.md](DEVELOPMENT.md#8-checklists-for-common-changes).

The maintainer reviews every pull request. Expect questions about design and
correctness; they are part of keeping the index trustworthy.

## Coding agents

AI coding agents follow the same rules, plus [AGENTS.md](AGENTS.md).
