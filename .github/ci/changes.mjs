import { execFileSync } from 'node:child_process'
import { appendFileSync } from 'node:fs'
import { relative } from 'node:path'
import { fileURLToPath } from 'node:url'

export const RULES = [
  { match: /^\.github\/(ci\/|workflows\/ci\.yml$)/, full: true },
  { match: /^\.github\/workflows\/release\.yml$/, installer: true, packages: true, workflows: true },
  { match: /^\.github\/workflows\/packages\.yml$/, packages: true, workflows: true },
  { match: /^\.github\/workflows\//, workflows: true },
  { match: /^\.github\/(ISSUE_TEMPLATE\/|PULL_REQUEST_TEMPLATE\.md$)/ },
  { match: /^docs\/ARCHITECTURE\.md$/, crates: ['compass-core'] },
  { match: /^(docs\/.*|[^/]+\.md)$/ },
  { match: /^(\.gitignore|scripts\/dev-env\.ps1|scripts\/vm\/.*|ui\/scripts\/window\/.*)$/ },
  { match: /^Cargo\.(toml|lock)$/, crates: 'all', installer: true, packages: true },
  { match: /^scripts\/(smoke-test\.(ps1|sh)|service-test\.sh)$/, crates: ['compass-cli'] },
  { match: /^packaging\/linux\/compass\.(service|sysusers)$/, crates: ['compass-cli'], packages: true },
  { match: /^scripts\/launcher-test(\.sh|-(portal|tray)\.py)$/, launcher: true },
  { match: /^(packaging\/linux\/.*|scripts\/(build-packages|package-test|package-launcher-test)\.sh)$/, packages: true },
  { match: /^scripts\/(build-installer|previous-release|release-tag|release-tag-test|setup-common|setup-test|update-feed|upgrade-test)\.ps1$/, installer: true },
  {
    match: /^crates\/compass-service\/src\/(launch\.rs|main\.rs|windows\/(install|path_env|running|startup)\.rs)$/,
    crates: 'own',
    installer: true,
  },
  { match: /^crates\/compass-ui\/icons-(tray-)?source\.svg$/, page: true },
  { match: /^crates\/compass-ui\/icons\//, crates: 'own', page: true },
  { match: /^crates\/compass-ui\/tauri\.conf\.json$/, crates: 'own', installer: true },
  { match: /^crates\/compass-ui\/(tauri\.(installer|updater)\.conf\.json|installer\/.*)$/, installer: true },
  { match: /^crates\//, crates: 'own' },
  { match: /^ui\/package(-lock)?\.json$/, page: true, installer: true },
  { match: /^ui\/src\/bindings\.ts$/, crates: ['compass-ui'], page: true },
  { match: /^ui\//, page: true },
]

export function workspaceFrom(metadata) {
  const members = new Set(metadata.packages.map((p) => p.name))
  return metadata.packages.map((p) => ({
    name: p.name,
    dir: relative(metadata.workspace_root, p.manifest_path).replaceAll('\\', '/').replace(/\/?Cargo\.toml$/, ''),
    deps: p.dependencies.filter((d) => members.has(d.name)).map((d) => d.name),
  }))
}

function ownCrate(path, workspace) {
  return workspace.find((c) => path.startsWith(`${c.dir}/`))?.name
}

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

export function classify(paths, workspace, { full = false, reason = '' } = {}) {
  const crates = new Set()
  const want = { page: false, launcher: false, installer: false, packages: false, workflows: false }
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
  const packages = (names) => names.map((name) => `-p ${name}`).join(' ')
  return {
    full,
    reason,
    crates: selected,
    cargo: selected.length === workspace.length ? '--workspace' : packages(selected),
    rust: selected.length > 0,
    linux: packages(selected),
    smoke: selected.includes('compass-cli') || selected.includes('compass-service'),
    ...want,
    launcher: want.launcher || want.page || selected.includes('compass-ui'),
  }
}

export function changedPaths(cwd = '.') {
  const git = (...args) => execFileSync('git', ['-c', 'core.quotepath=off', ...args], { cwd, encoding: 'utf8' })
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
    const jobs = { rustfmt: result.rust, windows: result.rust, linux: result.linux, 'launcher-page': result.page, 'launcher-linux': result.launcher, installer: result.installer, packages: result.packages, actionlint: result.workflows }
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
