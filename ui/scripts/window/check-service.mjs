// Service states (issue #21): the fatal screen for a service that is not
// running or not responding (a server that accepts and never replies), shown
// after the gate even with an empty query, and recovery by the retry. Stops
// and restarts the fixture host. `node check-service.mjs`, after `start.ps1`.
import { connect, check, finish, settled, sleep, ROOT, TEST as T, FIXTURE } from './lib.mjs'
import { readFileSync, writeFileSync, openSync } from 'node:fs'
import { spawn } from 'node:child_process'
import { join } from 'node:path'
import net from 'node:net'

const PIPE = '\\\\.\\pipe\\Compass.UiTest'
// layout.rs: BAR_HEIGHT and ALERT_HEIGHT.
const BAR = 56
const ALERT = 272
const p = await connect()
const screen = () =>
  p.eval(`({ h: innerHeight, alert: document.querySelector('[role=alert]')?.textContent ?? null, rows: document.querySelectorAll('[role=option]').length })`)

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
s = await p.until((x) => x.view === 'alert', 'the fatal screen', 5000)
let m = await settled(screen, (x) => x.h === ALERT)
check(
  s.fatalCode === 'service.not_running' && m.h === ALERT && /Search unavailable/.test(m.alert ?? '') && m.rows === 0,
  `fatal screen ${Date.now() - started} ms after typing with the host stopped (${m.h} px)`,
  { s, m },
)
check(/isn't running/.test(m.alert ?? ''), 'it says the service cannot be reached', m.alert)

// No applications alone without the service (decision on #21, replacing #16's).
await p.set('notepad')
s = await p.until((x) => !x.pending && x.status === 'not_running', 'an application query', 5000)
check(s.view === 'alert' && (await screen()).rows === 0, 'with the host stopped, an application query shows the fatal screen too', s)

// An empty query keeps it, and so does showing the window again: the bar
// first, then the fatal screen once the gate opens.
await p.set('')
s = await p.until((x) => x.view === 'alert' && x.query === '', 'the fatal screen with an empty query', 3000)
check((await settled(screen, (x) => x.h === ALERT)).h === ALERT, 'an empty query keeps the fatal screen')
await p.key('Escape')
await p.until((x) => !x.visible, 'hidden')
p.show()
await sleep(60)
m = await screen()
check(m.h === BAR, `shown again: the bar alone at first (${m.h} px)`, m)
started = Date.now()
s = await p.until((x) => x.view === 'alert', 'the fatal screen after the gate', 3000)
m = await settled(screen, (x) => x.h === ALERT)
check(m.h === ALERT, `then the fatal screen, ${Date.now() - started} ms later`, m.h)

// A server that accepts and never replies.
await p.set('q3 reports')
const held = []
const silent = net.createServer((socket) => { held.push(socket); socket.on('error', () => {}) })
await new Promise((resolve, reject) => silent.listen(PIPE, resolve).on('error', reject))
started = Date.now()
s = await p.until((x) => x.fatalCode === 'service.not_responding', 'not responding', 8000)
m = await screen()
check(/isn't responding/.test(m.alert ?? ''), `"not responding" after ${Date.now() - started} ms with a silent server`, m.alert)
// Typing while the service is silent: the newest query is answered after at most one deadline.
started = Date.now()
await p.type('-')
s = await p.until((x) => x.query === 'q3 reports-' && !x.pending && x.status !== null, 'the reply to the new query', 8000)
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
s = await p.until((x) => x.view === 'results' && x.status === 'ok' && x.rows.length > 0, 'recovery', 15000)
check(true, `rows are back ${Date.now() - started} ms after the host restarted, without typing`)
check(s.selected === 0, 'after a failure the first row is selected', s.selected)
check((await screen()).alert === null, 'and the fatal screen is gone')
p.close()
finish()
setTimeout(() => process.exit(), 200)
