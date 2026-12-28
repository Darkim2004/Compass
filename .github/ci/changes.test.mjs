import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join, relative, resolve } from 'node:path'
import { test } from 'node:test'
import { fileURLToPath } from 'node:url'
import { changedPaths, classify, workspaceFrom } from './changes.mjs'

const WORKSPACE = [
  { name: 'compass-core', dir: 'crates/compass-core', deps: [] },
  { name: 'compass-log', dir: 'crates/compass-log', deps: ['compass-core'] },
  { name: 'compass-windows', dir: 'crates/compass-windows', deps: ['compass-core'] },
  { name: 'compass-service', dir: 'crates/compass-service', deps: ['compass-core', 'compass-log', 'compass-windows'] },
  { name: 'compass-cli', dir: 'crates/compass-cli', deps: ['compass-core', 'compass-service'] },
  { name: 'compass-ui', dir: 'crates/compass-ui', deps: ['compass-core', 'compass-service', 'compass-log'] },
]
const ALL = WORKSPACE.map((c) => c.name).sort()
const LINUX = '-p compass-cli -p compass-core -p compass-log -p compass-service -p compass-ui -p compass-windows'
const LINUX_SERVICE = '-p compass-cli -p compass-service -p compass-ui'
const LAUNCHER = { crates: ['compass-ui'], rust: true, linux: '-p compass-ui', launcher: true }
const NOTHING = { full: false, crates: [], rust: false, linux: '', smoke: false, page: false, launcher: false, installer: false, packages: false, workflows: false }

function select(...paths) {
  const { cargo, reason, ...result } = classify(paths, WORKSPACE)
  return result
}
const expect = (fields) => ({ ...NOTHING, ...fields })

test('a page-only change runs the page checks and the launcher that shows it on Linux (#77)', () => {
  assert.deepEqual(select('ui/src/assets/compass.svg', 'ui/src/theme.css'), expect({ page: true, launcher: true }))
})

test('the generated payload types run the page and the launcher test that checks them', () => {
  assert.deepEqual(select('ui/src/bindings.ts'), expect({ ...LAUNCHER, page: true }))
})

test('documentation and templates run nothing', () => {
  const docs = ['README.md', 'DEVELOPMENT.md', 'LICENSE.md', 'docs/BENCHMARKS.md', '.github/ISSUE_TEMPLATE/01-bug.yml', '.github/PULL_REQUEST_TEMPLATE.md']
  assert.deepEqual(select(...docs), NOTHING)
  assert.deepEqual(select('.gitignore', 'scripts/dev-env.ps1', 'scripts/vm/vm.sh', 'scripts/vm/remote.ps1', 'ui/scripts/window/resize.mjs'), NOTHING)
  assert.deepEqual(select(), NOTHING)
})

test('the architecture document runs the core tests, which read its conditions table', () => {
  assert.deepEqual(select('docs/ARCHITECTURE.md'), expect({ crates: ALL, rust: true, linux: LINUX, smoke: true, launcher: true }))
})

test('a core change runs every Rust check', () => {
  const result = classify(['crates/compass-core/src/input.rs'], WORKSPACE)
  assert.deepEqual(result.crates, ALL)
  assert.equal(result.cargo, '--workspace')
  assert.equal(result.linux, LINUX)
  assert.ok(result.rust && result.smoke && result.launcher)
  assert.ok(!result.page && !result.installer && !result.full)
})

test('a CLI change checks the CLI alone, with the smoke test', () => {
  const result = classify(['crates/compass-cli/src/main.rs'], WORKSPACE)
  assert.equal(result.cargo, '-p compass-cli')
  assert.deepEqual(select('crates/compass-cli/src/main.rs'), expect({ crates: ['compass-cli'], rust: true, linux: '-p compass-cli', smoke: true }))
  for (const script of ['scripts/smoke-test.ps1', 'scripts/smoke-test.sh', 'scripts/service-test.sh']) {
    assert.deepEqual(select(script), expect({ crates: ['compass-cli'], rust: true, linux: '-p compass-cli', smoke: true }), script)
  }
})

test('a service change checks both of its clients', () => {
  const result = classify(['crates/compass-service/src/protocol.rs'], WORKSPACE)
  assert.equal(result.cargo, '-p compass-cli -p compass-service -p compass-ui')
  assert.equal(result.linux, LINUX_SERVICE)
  assert.ok(result.smoke)
  assert.deepEqual(classify(['crates/compass-service/src/scanner.rs'], WORKSPACE), result)
  assert.deepEqual(select('crates/compass-log/src/lib.rs').crates, ['compass-cli', 'compass-log', 'compass-service', 'compass-ui'])
})

test('a launcher change checks the launcher on both systems, without the smoke test', () => {
  assert.deepEqual(select('crates/compass-ui/src/shell.rs'), expect(LAUNCHER))
  assert.deepEqual(select('crates/compass-ui/capabilities/default.json'), expect(LAUNCHER))
  assert.deepEqual(select('scripts/launcher-test.sh'), expect({ launcher: true }))
  assert.deepEqual(select('scripts/launcher-test-portal.py'), expect({ launcher: true }))
  assert.deepEqual(select('scripts/launcher-test-tray.py'), expect({ launcher: true }))
})

test('artwork: sources run the artwork check, committed icons also the launcher', () => {
  assert.deepEqual(select('crates/compass-ui/icons-source.svg', 'crates/compass-ui/icons-tray-source.svg'), expect({ page: true, launcher: true }))
  assert.deepEqual(select('crates/compass-ui/icons/tray-16.png'), expect({ ...LAUNCHER, page: true }))
  assert.deepEqual(select('ui/scripts/render-icon.cjs'), expect({ page: true, launcher: true }))
})

test('packaging builds the setup', () => {
  for (const path of ['crates/compass-ui/tauri.installer.conf.json', 'crates/compass-ui/tauri.updater.conf.json', 'crates/compass-ui/installer/hooks.nsh', 'scripts/build-installer.ps1', 'scripts/release-tag.ps1', 'scripts/release-tag-test.ps1', 'scripts/setup-test.ps1', 'scripts/setup-common.ps1', 'scripts/upgrade-test.ps1', 'scripts/previous-release.ps1', 'scripts/update-feed.ps1']) {
    assert.deepEqual(select(path), expect({ installer: true }), path)
  }
  assert.deepEqual(select('crates/compass-ui/tauri.conf.json'), expect({ ...LAUNCHER, installer: true }))
  assert.deepEqual(select('.github/workflows/release.yml'), expect({ installer: true, packages: true, workflows: true }))
})

test('what goes into the Linux packages builds and installs them', () => {
  for (const path of ['packaging/linux/nfpm.yaml', 'packaging/linux/postinstall.sh', 'scripts/build-packages.sh', 'scripts/package-test.sh', 'scripts/package-launcher-test.sh']) {
    assert.deepEqual(select(path), expect({ packages: true }), path)
  }
  for (const path of ['packaging/linux/compass.service', 'packaging/linux/compass.sysusers']) {
    assert.deepEqual(select(path), expect({ crates: ['compass-cli'], rust: true, linux: '-p compass-cli', smoke: true, packages: true }), path)
  }
  assert.deepEqual(select('.github/workflows/packages.yml'), expect({ packages: true, workflows: true }))
})

test("the service's installation code also builds and runs the setup", () => {
  const service = { crates: ['compass-cli', 'compass-service', 'compass-ui'], rust: true, linux: LINUX_SERVICE, smoke: true, launcher: true }
  for (const path of ['launch.rs', 'main.rs', 'windows/install.rs', 'windows/path_env.rs', 'windows/running.rs', 'windows/startup.rs']) {
    assert.deepEqual(select(`crates/compass-service/src/${path}`), expect({ ...service, installer: true }), path)
  }
  assert.deepEqual(select('crates/compass-service/src/windows/service_manager.rs'), expect(service))
})

test('manifests and lockfiles reach everything that builds from them', () => {
  for (const path of ['Cargo.toml', 'Cargo.lock']) {
    assert.deepEqual(select(path), expect({ crates: ALL, rust: true, linux: LINUX, smoke: true, launcher: true, installer: true, packages: true }), path)
  }
  assert.deepEqual(select('ui/package-lock.json'), expect({ page: true, launcher: true, installer: true }))
})

test('a mixed change runs the union', () => {
  assert.deepEqual(
    select('crates/compass-cli/src/main.rs', 'ui/src/App.tsx', 'README.md'),
    expect({ crates: ['compass-cli'], rust: true, linux: '-p compass-cli', smoke: true, page: true, launcher: true }),
  )
})

test('CI itself, unknown paths and unknown crates run everything', () => {
  const everything = expect({ full: true, crates: ALL, rust: true, linux: LINUX, smoke: true, page: true, launcher: true, installer: true, packages: true, workflows: true })
  for (const path of ['.github/workflows/ci.yml', '.github/ci/changes.mjs', 'rust-toolchain.toml', 'crates/compass-new/src/lib.rs']) {
    assert.deepEqual(select('README.md', path), everything, path)
  }
  assert.match(classify(['rust-toolchain.toml'], WORKSPACE).reason, /no rule for rust-toolchain\.toml/)
  assert.deepEqual(classify([], WORKSPACE, { full: true }).cargo, '--workspace')
  assert.deepEqual(select('.github/workflows/other.yml'), expect({ workflows: true }))
})

test('a pull request lists both sides of a rename, and deletions', () => {
  const repo = mkdtempSync(join(tmpdir(), 'compass-changes-'))
  try {
    const git = (...args) => execFileSync('git', ['-c', 'user.name=ci', '-c', 'user.email=ci@example.invalid', ...args], { cwd: repo, stdio: 'pipe' })
    const write = (path, text) => {
      mkdirSync(dirname(join(repo, path)), { recursive: true })
      writeFileSync(join(repo, path), text)
    }
    git('init', '-q', '-b', 'main')
    write('crates/compass-cli/src/moved.rs', 'fn main() {}\n')
    write('crates/compass-core/src/gone.rs', '\n')
    git('add', '.')
    git('commit', '-q', '-m', 'base')
    git('switch', '-q', '-c', 'topic')
    mkdirSync(join(repo, 'ui', 'src'), { recursive: true })
    git('mv', 'crates/compass-cli/src/moved.rs', 'ui/src/moved.rs')
    git('rm', '-q', 'crates/compass-core/src/gone.rs')
    git('commit', '-q', '-m', 'move')
    git('switch', '-q', 'main')
    write('README.md', 'later on main\n')
    git('add', '.')
    git('commit', '-q', '-m', 'main moves on')
    git('merge', '-q', '--no-ff', '-m', 'merge', 'topic')
    assert.deepEqual(changedPaths(repo).sort(), ['crates/compass-cli/src/moved.rs', 'crates/compass-core/src/gone.rs', 'ui/src/moved.rs'])
    git('checkout', '-q', 'HEAD^2')
    assert.throws(() => changedPaths(repo))
  } finally {
    rmSync(repo, { recursive: true, force: true })
  }
})

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..', '..')
const real = workspaceFrom(JSON.parse(execFileSync('cargo', ['metadata', '--no-deps', '--format-version', '1'], { cwd: root, encoding: 'utf8', maxBuffer: 64 << 20 })))

test('every workspace crate is selected by its own sources', () => {
  assert.deepEqual(real.map((c) => c.name).sort(), ALL, 'update WORKSPACE above to the real graph')
  for (const crate of real) {
    const result = classify([`${crate.dir}/src/lib.rs`], real)
    assert.ok(!result.full && result.crates.includes(crate.name), crate.name)
  }
})

test('a file a crate embeds from outside its directory selects that crate', () => {
  const sources = (dir) => readdirSync(dir, { withFileTypes: true, recursive: true })
    .filter((e) => e.isFile() && e.name.endsWith('.rs'))
    .map((e) => join(e.parentPath, e.name))
  for (const crate of real) {
    const dir = join(root, crate.dir)
    for (const file of sources(join(dir, 'src'))) {
      for (const [, path] of readFileSync(file, 'utf8').matchAll(/include_(?:str|bytes)!\(\s*"([^"]+)"/g)) {
        const target = relative(root, resolve(dirname(file), path)).replaceAll('\\', '/')
        if (target.startsWith(`${crate.dir}/`)) continue
        const result = classify([target], real)
        assert.ok(result.full || result.crates.includes(crate.name), `${target}, embedded by ${crate.name}, does not select it`)
      }
    }
  }
})
