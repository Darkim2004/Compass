import { connect, check, finish, settled, sleep, startHost, stopHost, until, PIPE, SHOW_WITHIN } from './lib.mjs'
import net from 'node:net'

const BAR = 56
const ALERT = 272
const p = await connect()
const screen = (ms) =>
  p.eval(`({ h: innerHeight, alert: document.querySelector('[role=alert]')?.textContent ?? null, rows: document.querySelectorAll('[role=option]').length })`, ms)

p.show()
await p.set('')
let s = await p.set('q3 report')
console.log('     host state at start:', s.status)

stopHost()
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
const needle = () => p.eval(`getComputedStyle(document.querySelector('.compass-needle')).rotate`)
const turns = []
for (let at = 0; at < 12; at++) {
  turns.push(await needle())
  await sleep(100)
}
const reduced = await p.eval(`matchMedia('(prefers-reduced-motion: reduce)').matches`)
check(new Set(turns).size > (reduced ? 0 : 3), `the needle of the mark ${reduced ? 'is still (reduced motion)' : 'turns'}`, turns)

await p.set('notepad')
s = await p.until((x) => !x.pending && x.status === 'not_running', 'an application query', 5000)
check(s.view === 'alert' && (await screen()).rows === 0, 'with the host stopped, an application query shows the fatal screen too', s)

await p.set('')
s = await p.until((x) => x.view === 'alert' && x.query === '', 'the fatal screen with an empty query', 3000)
check((await settled(screen, (x) => x.h === ALERT)).h === ALERT, 'an empty query keeps the fatal screen')
await p.key('Escape')
await p.until((x) => !x.visible, 'hidden')
await p.eval(`(() => {
  const hidden = window.__compass.state().session
  const giveUp = performance.now() + ${SHOW_WITHIN + 5000}
  window.__firstShown = null
  const look = () => {
    const state = window.__compass.state()
    if (state.session !== hidden) window.__firstShown = { view: state.view, h: innerHeight, visible: state.visible }
    else if (performance.now() < giveUp) requestAnimationFrame(look)
  }
  requestAnimationFrame(look)
})()`)
p.show()
started = Date.now()
const first = await until((ms) => p.eval('window.__firstShown', ms), (x) => x !== null, 'the first frame after the show', 3000)
check(first.view === 'bar' && first.h === BAR, `shown again: the bar alone at first (${first.h} px)`, first)
s = await p.until((x) => x.view === 'alert', 'the fatal screen after the gate', 3000)
m = await settled(screen, (x) => x.h === ALERT)
check(m.h === ALERT, `then the fatal screen, ${Date.now() - started} ms later`, m.h)

await p.set('q3 reports')
const held = []
const silent = net.createServer((socket) => { held.push(socket); socket.on('error', () => {}) })
await new Promise((resolve, reject) => silent.listen(PIPE, resolve).on('error', reject))
started = Date.now()
s = await p.until((x) => x.fatalCode === 'service.not_responding', 'not responding', 8000)
m = await screen()
check(/isn't responding/.test(m.alert ?? ''), `"not responding" after ${Date.now() - started} ms with a silent server`, m.alert)
started = Date.now()
await p.type('-')
s = await p.until((x) => x.query === 'q3 reports-' && !x.pending && x.status !== null, 'the reply to the new query', 8000)
check(s.status === 'not_responding' && Date.now() - started < 4500, `a new query is answered ${Date.now() - started} ms later`, s.status)
held.forEach((socket) => socket.destroy())
await new Promise((resolve) => silent.close(resolve))
console.log('     silent server closed')

await p.set('q3 report')
startHost()
started = Date.now()
s = await p.until((x) => x.view === 'results' && x.status === 'ok' && x.rows.length > 0, 'recovery', 15000)
check(true, `rows are back ${Date.now() - started} ms after the host restarted, without typing`)
check(s.selected === 0, 'after a failure the first row is selected', s.selected)
check((await screen()).alert === null, 'and the fatal screen is gone')
const home = await settled(needle, (rotate) => rotate === 'none' || parseFloat(rotate) % 360 === 0)
check(home === 'none' || parseFloat(home) % 360 === 0, 'the needle is back where it is drawn', home)
p.close()
finish()
setTimeout(() => process.exit(), 200)
