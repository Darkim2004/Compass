// The window's behaviour against the fixture host: sizes, keys, mouse, the
// states of the results area, failed actions, Esc, reopening.
// `node check-window.mjs [screenshot.png]`, after `start.ps1`.
import { spawnSync } from 'node:child_process'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { connect, check, finish, sleep, FIXTURE } from './lib.mjs'

const SCRIPTS = dirname(fileURLToPath(import.meta.url))

const p = await connect()
const metrics = () =>
  p.eval(`(() => { const l = document.getElementById('compass-results'); return {
    h: innerHeight, focus: document.activeElement?.id ?? null,
    scrollTop: l?.scrollTop ?? null, clientHeight: l?.clientHeight ?? null, scrollHeight: l?.scrollHeight ?? null,
    rows: document.querySelectorAll('[role=option]').length,
    selectedRows: [...document.querySelectorAll('[role=option][aria-selected=true]')].map((r) => r.id),
    active: document.getElementById('compass-input').getAttribute('aria-activedescendant'),
    alert: document.querySelector('[role=alert]')?.textContent ?? null,
    status: document.querySelector('[role=status]')?.textContent ?? null,
  } })()`)
const rowBox = (index) =>
  p.eval(`(() => { const r = document.getElementById('compass-row-${index}').getBoundingClientRect(); const l = document.getElementById('compass-results').getBoundingClientRect(); return { top: r.top, bottom: r.bottom, x: r.left + 200, y: r.top + r.height / 2, listTop: l.top, listBottom: l.bottom } })()`)

// Start from a shown, empty window.
p.show()
await sleep(300)
await p.set('')
let s = await p.state()
let m = await metrics()
check(!s.expanded && m.h === 56 && s.rows.length === 0, 'empty query: collapsed, bar only (56 px)', { s, m })
check(m.focus === 'compass-input', 'the input has the focus')

// A lone Alt press in the window does not enter menu mode, which swallowed the
// next key (#44). `keymenu.ps1` posts the command it produces; no key is typed.
const menu = JSON.parse(
  spawnSync('powershell', ['-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', join(SCRIPTS, 'keymenu.ps1')], { encoding: 'utf8' })
    .stdout.trim()
    .split(/\r?\n/)
    .pop(),
)
check(menu.visible && (menu.after & 0x4) === 0, 'SC_KEYMENU (a lone Alt press) does not enter menu mode', menu)

// Typing.
await p.type('note')
s = await p.until((x) => !x.pending && x.rowsRevision === x.revision, 'results for note')
m = await metrics()
check(s.status === 'ok' && s.rows.length > 8 && s.selected === 0, 'typed query: rows, first selected', s.rows.length)
check(m.h === 432, 'expanded window is 432 px (bar, 8 rows, footer)', m.h)
check(m.clientHeight === 336, 'the list shows 8 rows (336 px)', m.clientHeight)
// The catalog is the fixture's Start Menu alone (start.ps1): its shortcut is
// the app "Notepad Copy", which takes the place of the shortcut's and the
// program's own rows.
const app = `shell:AppsFolder\\${FIXTURE}\\Projects\\alpha\\notepad-copy.exe`
check(s.rows[0] === app, 'the fixture app ranks first', s.rows[0])
check(
  !s.rows.some((path) => path !== app && (path.endsWith('Notepad Copy.lnk') || path.endsWith('notepad-copy.exe'))),
  'its shortcut and program are not shown as files',
  s.rows,
)
const shownName = await p.eval(`document.querySelector('#compass-row-0 span').textContent`)
check(shownName === 'Notepad Copy', 'the app is shown by its name', shownName)
check(m.selectedRows.join() === 'compass-row-0' && m.active === 'compass-row-0', 'aria-selected and aria-activedescendant follow')

// Selection keys.
await p.key('ArrowDown')
await p.key('ArrowDown')
s = await p.state()
check(s.selected === 2, 'ArrowDown twice selects row 2', s.selected)
for (let i = 0; i < 5; i++) await p.key('ArrowUp')
s = await p.state()
check(s.selected === 0, 'ArrowUp does not wrap', s.selected)
await p.key('PageDown')
s = await p.state()
let box = await rowBox(s.selected)
check(s.selected === 8, 'PageDown moves by the 8 visible rows', s.selected)
check(box.top >= box.listTop && box.bottom <= box.listBottom, 'the selected row is scrolled into view', box)
for (let i = 0; i < 10; i++) await p.key('PageDown')
s = await p.state()
m = await metrics()
check(s.selected === s.rows.length - 1, 'PageDown stops at the last row', [s.selected, s.rows.length])
check(Math.abs(m.scrollTop + m.clientHeight - m.scrollHeight) <= 1, 'the list is scrolled to its end', m)
await p.key('PageUp')
s = await p.state()
check(s.selected === s.rows.length - 9, 'PageUp moves back by 8', s.selected)
await p.key('Tab')
m = await metrics()
check(m.focus === 'compass-input', 'Tab keeps the focus in the input')

// A new query resets the selection and the scroll.
await p.type('s')
s = await p.until((x) => !x.pending && x.rowsRevision === x.revision && x.query === 'notes', 'results for notes')
m = await metrics()
check(s.selected === 0 && m.scrollTop === 0, 'a new query selects the first row and scrolls to the top', [s.selected, m.scrollTop])

// Mouse: a move selects, a still pointer does not.
p.show()
await sleep(300)
s = await p.set('note')
box = await rowBox(5)
await p.mouse('mouseMoved', box.x, box.y)
s = await p.state()
check(s.selected === 0, 'the first mouse event after showing does not select (a window opened under a still pointer)', s.selected)
box = await rowBox(3)
await p.mouse('mouseMoved', box.x, box.y)
s = await p.state()
check(s.selected === 3, 'moving the mouse over a row selects it', s.selected)
await p.key('ArrowDown')
await p.mouse('mouseMoved', box.x, box.y)
s = await p.state()
check(s.selected === 4, 'a pointer that did not move does not take the selection back', s.selected)
m = await metrics()
check(m.focus === 'compass-input', 'the input keeps the focus after mouse use')

// No matches, hidden files.
s = await p.set('zzzzqqqq')
m = await metrics()
check(s.status === 'ok' && s.rows.length === 0 && m.status === 'No matches', 'no results: a muted "No matches" row', m.status)
s = await p.set('hidden-notes')
const dim = await p.eval(`getComputedStyle(document.querySelector('#compass-row-0 span')).opacity`)
check(s.rows.length === 1 && Number(dim) < 1, 'a hidden file shows its name at lower opacity', dim)

// Wildcards go through with fuzzy off.
s = await p.set('*.pdf')
check(s.status === 'ok' && s.rows.length === 1 && s.rows[0].endsWith('report.pdf'), 'a wildcard query works', s)
s = await p.set('nots')
check(s.status === 'ok' && s.rows.some((r) => r.endsWith('notes.txt')), 'a typo still finds notes.txt (fuzzy on)', s.rows.slice(0, 3))

// A failed action shows an error row and keeps the window open.
const missing = join(FIXTURE, 'Documents', 'gone.txt')
s = await p.set('note-60')
check(s.rows[0].endsWith('note-60.txt'), 'note-60 first', s.rows[0])
const { renameSync } = await import('node:fs')
const real = s.rows[0]
renameSync(real, missing)
await p.key('Enter')
s = await p.until((x) => x.actionError !== null, 'the action error', 4000).catch((e) => ({ error: String(e) }))
m = await metrics()
check(typeof s.actionError === 'string' && m.alert === s.actionError && s.visible, 'Enter on a vanished file: error row, window stays open', s.actionError ?? s)
console.log('     error text:', s.actionError)
await p.key('Enter', { ctrl: true })
s = await p.until((x) => x.actionError !== null, 'the reveal error', 4000).catch((e) => ({ error: String(e) }))
console.log('     reveal error text:', s.actionError ?? s.error)
renameSync(missing, real)
await p.type('x')
s = await p.until((x) => !x.pending, 'reply')
check(s.actionError === null, 'the error row goes with the next query change', s.actionError)

// Escape: clear, then hide; a second launch shows again.
await p.set('note')
await p.key('Escape')
s = await p.state()
m = await metrics()
check(s.text === '' && !s.expanded && m.h === 56 && s.visible, 'Esc clears the query and collapses', { s, m })
await p.key('Escape')
s = await p.until((x) => !x.visible, 'hidden')
check(!s.visible, 'Esc on an empty query hides the window')
const session = s.session
p.show()
s = await p.until((x) => x.visible, 'shown')
check(s.session === session + 1, 'showing starts a new session', [session, s.session])

// Reopening with a query: expanded at once, rerun, selection kept by path.
await p.set('note')
await p.key('ArrowDown')
await p.key('ArrowDown')
await p.key('ArrowDown')
s = await p.state()
const kept = s.rows[s.selected]
await p.eval(`window.__TAURI_INTERNALS__.invoke('hide')`)
await p.until((x) => !x.visible, 'hidden')
p.show()
s = await p.until((x) => x.visible && !x.pending, 'shown again')
m = await metrics()
const selection = await p.eval(`(() => { const i = document.getElementById('compass-input'); return [i.selectionStart, i.selectionEnd, i.value.length] })()`)
check(m.h === 432 && s.rows.length > 8, 'reopened with its query: expanded with rows', m.h)
check(s.rows[s.selected] === kept, 'the refresh keeps the selected entry', [kept, s.rows[s.selected]])
check(selection[0] === 0 && selection[1] === selection[2] && m.focus === 'compass-input', 'the previous query is selected in the input', selection)

if (process.argv[2]) await p.shot(process.argv[2])
p.close()
finish()
