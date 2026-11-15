// Service states: not running, not responding (a server that accepts and
// never replies), and recovery by the retry. Stops and restarts the fixture
// host. `node check-service.mjs`, after `start.ps1`.
import { connect, check, finish, ROOT, TEST as T, FIXTURE } from './lib.mjs'
import { readFileSync, writeFileSync, openSync } from 'node:fs'
import { spawn } from 'node:child_process'
import { join } from 'node:path'
import net from 'node:net'

const PIPE = '\\\\.\\pipe\\Compass.UiTest'
const p = await connect()

// The queries match a fixture file and, being that specific, no application
// (the catalog is this machine's: `report` alone finds AMD's Bug Report Tool):
// with the host down, an application would still be shown.
p.show()
await p.set('')
let s = await p.set('q3 report')
console.log('     host state at start:', s.status)

// Stop the host.
try {
  process.kill(Number(readFileSync(`${T}\\host.pid`, 'utf8').trim()))
} catch {
  // Already stopped by an earlier run.
}
let started = Date.now()
await p.type('s')
s = await p.until((x) => x.status === 'not_running', 'the not running row', 5000)
check(s.statusRow === 'The Compass service is not running', `"not running" row ${Date.now() - started} ms after typing with the host stopped`, s.statusRow)

// Applications do not need the service (issue #16): every Windows has a
// Notepad in its Start menu.
await p.set('notepad')
s = await p.until((x) => x.status === 'ok' && !x.pending, 'applications without the service', 5000).catch((e) => ({ error: String(e) }))
check(
  s.rows?.some((path) => path.startsWith('shell:AppsFolder\\')) &&
    s.footerWarning === 'The Compass service is not running: only applications are shown',
  'with the host stopped, an application query shows the application and why files are missing',
  s,
)
await p.set('q3 reports')
await p.until((x) => x.status === 'not_running', 'the not running row again', 5000)

// A server that accepts and never replies.
const held = []
const silent = net.createServer((socket) => { held.push(socket); socket.on('error', () => {}) })
await new Promise((resolve, reject) => silent.listen(PIPE, resolve).on('error', reject))
started = Date.now()
s = await p.until((x) => x.status === 'not_responding', 'the not responding row', 8000)
check(s.statusRow === 'The Compass service is not responding', `"not responding" row after ${Date.now() - started} ms with a silent server`, s.statusRow)
// Typing while the service is silent: the newest query is answered after at most one deadline.
started = Date.now()
await p.type('-')
s = await p.until((x) => x.query === 'q3 reports-' && !x.pending && x.rowsRevision === x.revision, 'the reply to the new query', 8000)
check(s.status === 'not_responding' && Date.now() - started < 4500, `a new query is answered ${Date.now() - started} ms later`, s.status)
held.forEach((socket) => socket.destroy())
await new Promise((resolve) => silent.close(resolve))
console.log('     silent server closed')

// The real host again: the retry recovers by itself.
await p.set('q3 report')
const host = spawn(join(ROOT, 'target', 'release', 'compass-service.exe'), ['--foreground'], {
  env: { ...process.env, COMPASS_DATA_DIR: `${T}\\data`, COMPASS_ROOTS: FIXTURE, COMPASS_PIPE_NAME: PIPE },
  detached: true,
  stdio: ['ignore', openSync(`${T}\\host-out.log`, 'a'), openSync(`${T}\\host-err.log`, 'a')],
})
host.unref()
writeFileSync(`${T}\\host.pid`, String(host.pid))
started = Date.now()
s = await p.until((x) => x.status === 'ok' && x.rows.length > 0 && x.footerWarning === null, 'recovery', 15000)
check(true, `rows are back ${Date.now() - started} ms after the host restarted, without typing`)
check(s.selected === 0, 'after a failure the first row is selected', s.selected)
p.close()
finish()
setTimeout(() => process.exit(), 200)
