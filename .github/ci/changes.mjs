// Decides which CI jobs a change needs (issue #78). ci.yml's `changes` job runs
// it; every other job reads its outputs, and `ci-gate` checks the results.
//
// A changed file selects workspace crates, other checks, or nothing. The
// crates are closed over their reverse dependencies, read from
// `cargo metadata`, so a new crate or dependency needs no change here. A path
// no rule knows selects everything: an unknown path fails toward testing.
//
// In CI (GITHUB_ACTIONS set) a pull request is classified by the diff of the
// checked-out merge commit against its first parent, the base; any other
// event runs everything. Locally, it classifies the paths given:
//   node .github/ci/changes.mjs crates/compass-cli/src/main.rs ui/src/App.tsx
//   node .github/ci/changes.mjs $(git diff --name-only --no-renames main...)

import { execFileSync } from 'node:child_process'
import { appendFileSync } from 'node:fs'
import { relative } from 'node:path'
import { fileURLToPath } from 'node:url'

// The first rule matching a path decides it. `crates` names packages (or `own`,
// the crate whose directory holds the path); `page` is the launcher page and
// artwork job, `installer` the setup build, `workflows` actionlint, `full`
// everything, and a rule with no effect selects nothing.
export const RULES = [
  // The classifier and the workflow it drives check themselves with everything.
  { match: /^\.github\/(ci\/|workflows\/ci\.yml$)/, full: true },
  { match: /^\.github\/workflows\/release\.yml$/, installer: true, workflows: true },
  { match: /^\.github\/workflows\//, workflows: true },
  { match: /^\.github\/(ISSUE_TEMPLATE\/|PULL_REQUEST_TEMPLATE\.md$)/ },
  // compass-core's tests read the conditions table (§8.1).
  { match: /^docs\/ARCHITECTURE\.md$/, crates: ['compass-core'] },
  { match: /^(docs\/.*|[^/]+\.md)$/ },
  // Developer tools no job runs: the manual window checks, the dev shell.
  { match: /^(\.gitignore|scripts\/dev-env\.ps1|ui\/scripts\/window\/.*)$/ },
  // The manifest holds the version and profiles, the lockfile the `tauri`
  // crate that `tauri build` checks against its CLI.
  { match: /^Cargo\.(toml|lock)$/, crates: 'all', installer: true },
  // The smoke test runs with the CLI (see `smoke` below).
  { match: /^scripts\/smoke-test\.ps1$/, crates: ['compass-cli'] },
  { match: /^scripts\/(build-installer|setup-test|update-feed)\.ps1$/, installer: true },
  // What the setup's hooks run: `--stop` and `--installer-*` (launch.rs, and
  // main.rs for their exit codes), the service registration, the PATH entry
  // and the launcher's startup entries.
  {
    match: /^crates\/compass-service\/src\/(launch\.rs|main\.rs|windows\/(install|path_env|startup)\.rs)$/,
    crates: 'own',
    installer: true,
  },
  // Icon sources are not compiled; the artwork check compares them with the
  // committed icons, which are.
  { match: /^crates\/compass-ui\/icons-(tray-)?source\.svg$/, page: true },
  { match: /^crates\/compass-ui\/icons\//, crates: 'own', page: true },
  { match: /^crates\/compass-ui\/tauri\.conf\.json$/, crates: 'own', installer: true },
  { match: /^crates\/compass-ui\/(tauri\.(installer|updater)\.conf\.json|installer\/.*)$/, installer: true },
  { match: /^crates\//, crates: 'own' },
  // The page's dependencies include the Tauri CLI that builds the setup.
  { match: /^ui\/package(-lock)?\.json$/, page: true, installer: true },
  { match: /^ui\//, page: true },
]

/**
 * The workspace's crates from `cargo metadata --no-deps` output: each one's
 * name, directory relative to the workspace root (with `/`), and the
 * workspace crates it depends on, of any kind (normal, build or dev).
 */
export function workspaceFrom(metadata) {
  const members = new Set(metadata.packages.map((p) => p.name))
  return metadata.packages.map((p) => ({
    name: p.name,
    dir: relative(metadata.workspace_root, p.manifest_path).replaceAll('\\', '/').replace(/\/?Cargo\.toml$/, ''),
    deps: p.dependencies.filter((d) => members.has(d.name)).map((d) => d.name),
  }))
}

/** The crate whose directory holds `path`, or undefined. */
function ownCrate(path, workspace) {
  return workspace.find((c) => path.startsWith(`${c.dir}/`))?.name
}

/** `names` and every crate that depends on one of them, directly or not. */
function withDependents(names, workspace) {
  const closed = new Set(names)
  for (let grew = true; grew; ) {
    grew = false
    for (const crate of workspace) {
      if (!closed.has(crate.name) && crate.deps.some((d) => closed.has(d))) {
        closed.add(crate.name)
        grew = true
      }
    }
  }
  return closed
}

/**
 * What the changed `paths` need. `full` (any event but a pull request) selects
 * everything. Returns the selection and, when it is full, why.
 */
export function classify(paths, workspace, { full = false, reason = '' } = {}) {
  const crates = new Set()
  const want = { page: false, installer: false, workflows: false }
  for (const path of full ? [] : paths) {
    const rule = RULES.find((r) => r.match.test(path))
    const own = ownCrate(path, workspace)
    if (!rule || rule.full || (rule.crates === 'own' && !own)) {
      full = true
      reason = !rule ? `no rule for ${path}` : rule.full ? `${path} is part of CI` : `${path} is in no workspace crate`
      break
    }
    if (rule.crates === 'all') workspace.forEach((c) => crates.add(c.name))
    else if (rule.crates === 'own') crates.add(own)
    else rule.crates?.forEach((name) => crates.add(name))
    for (const job of Object.keys(want)) want[job] ||= Boolean(rule[job])
  }
  if (full) {
    workspace.forEach((c) => crates.add(c.name))
    Object.keys(want).forEach((job) => (want[job] = true))
  }
  const selected = [...withDependents(crates, workspace)].sort()
  return {
    full,
    reason,
    crates: selected,
    // Clippy and the tests take the selected crates only, so a CLI change
    // does not compile the launcher.
    cargo: selected.length === workspace.length ? '--workspace' : selected.map((c) => `-p ${c}`).join(' '),
    rust: selected.length > 0,
    core: selected.includes('compass-core'),
    // The smoke test drives the CLI against the service.
    smoke: selected.includes('compass-cli') || selected.includes('compass-service'),
    ...want,
  }
}

/**
 * The files a pull request changes: the checked-out merge commit against its
 * first parent. A rename is listed as a deletion and an addition, so both
 * paths are classified.
 */
export function changedPaths(cwd = '.') {
  const git = (...args) => execFileSync('git', ['-c', 'core.quotepath=off', ...args], { cwd, encoding: 'utf8' })
  // Fails unless HEAD is a merge commit: the gate then fails too.
  git('rev-parse', '--verify', '--quiet', 'HEAD^2')
  return git('diff', '--name-only', '--no-renames', '-z', 'HEAD^1', 'HEAD').split('\0').filter(Boolean)
}

function main() {
  const metadata = JSON.parse(execFileSync('cargo', ['metadata', '--no-deps', '--format-version', '1'], { encoding: 'utf8', maxBuffer: 64 << 20 }))
  const workspace = workspaceFrom(metadata)
  const event = process.env.GITHUB_EVENT_NAME
  let result
  if (!process.env.GITHUB_ACTIONS) result = classify(process.argv.slice(2), workspace)
  else if (event === 'pull_request') result = classify(changedPaths(), workspace)
  else result = classify([], workspace, { full: true, reason: `a ${event} run checks everything` })

  const outputs = Object.entries(result).map(([key, value]) => `${key}=${Array.isArray(value) ? value.join(' ') : value}`)
  console.log(outputs.join('\n'))
  if (process.env.GITHUB_OUTPUT) appendFileSync(process.env.GITHUB_OUTPUT, `${outputs.join('\n')}\n`)
  if (process.env.GITHUB_STEP_SUMMARY) {
    const jobs = { rustfmt: result.rust, windows: result.rust, 'portable-core': result.core, 'launcher-page': result.page, installer: result.installer, actionlint: result.workflows }
    const lines = [
      '### Selected jobs',
      result.full ? `Everything: ${result.reason}.` : 'Selected from the changed paths.',
      '',
      ...Object.entries(jobs).map(([job, on]) => `- ${on ? 'runs' : 'skipped'}: \`${job}\``),
      '',
      `Crates: ${result.crates.length ? result.crates.map((c) => `\`${c}\``).join(', ') : 'none'}${result.smoke ? ', with the smoke test' : ''}.`,
    ]
    appendFileSync(process.env.GITHUB_STEP_SUMMARY, `${lines.join('\n')}\n`)
  }
}

if (process.argv[1] === fileURLToPath(import.meta.url)) main()
