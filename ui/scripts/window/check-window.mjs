// The window's behaviour against the fixture host: sizes, keys, mouse, the
// states of the results area, failed actions, Esc, reopening.
// `node check-window.mjs [screenshot.png]`, after `start.ps1`.
import { spawnSync } from 'node:child_process'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { connect, check, finish, settled, sleep, FIXTURE } from './lib.mjs'

const SCRIPTS = dirname(fileURLToPath(import.meta.url))

const p = await connect()
const metrics = () =>
  p.eval(`(() => { const l = document.getElementById('compass-results'); return {
    h: innerHeight, focus: document.activeElement?.id ?? null,
    scrollTop: l?.scrollTop ?? null, clientHeight: l?.clientHeight ?? null, scrollHeight: l?.scrollHeight ?? null,
    rows: document.querySelectorAll('[role=option]').length,
    selectedRows: [...document.querySelectorAll('[role=option][aria-selected=true]')].map((r) => r.id),
    active: document.getElementById('compass-input').getAttribute('aria-activedescendant'),
    // The cards above the results, the status region that announces them and
    // the count, and the muted row before the list ("No matches").
    cards: [...document.querySelectorAll('[data-notices] > div')].map((card) => card.textContent),
    status: document.querySelector('[role=status]')?.textContent ?? null,
    empty: document.getElementById('compass-results')?.previousElementSibling?.textContent ?? null,
  } })()`)
const rowBox = (index) =>
  p.eval(`(() => { const r = document.getElementById('compass-row-${index}').getBoundingClientRect(); const l = document.getElementById('compass-results').getBoundingClientRect(); return { top: r.top, bottom: r.bottom, x: r.left + 200, y: r.top + r.height / 2, listTop: l.top, listBottom: l.bottom } })()`)

// Start from a shown, empty window.
p.show()
await sleep(300)
await p.set('')
let s = await p.state()
let m = await settled(metrics, (x) => x.h === 56)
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
m = await settled(metrics, (x) => x.h === 432)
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
check(s.status === 'ok' && s.rows.length === 0 && m.empty === 'No matches' && m.status === 'No matches', 'no results: a muted "No matches" row, announced', m)
s = await p.set('hidden-notes')
// The muted text colour, resolved the same way as the name's.
const dim = await p.eval(`(() => {
  const muted = document.createElement('span')
  muted.className = 'text-muted'
  document.body.append(muted)
  const expected = getComputedStyle(muted).color
  muted.remove()
  return { name: getComputedStyle(document.querySelector('#compass-row-0 span')).color, expected }
})()`)
check(s.rows.length === 1 && dim.name === dim.expected, 'a hidden file shows its name in the muted colour', dim)
const kind = await p.eval(`document.querySelector('#compass-row-0 > span:last-child').textContent`)
check(kind.endsWith(' · Hidden'), 'and says so in its type label, not by colour alone', kind)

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
check(typeof s.actionError === 'string' && m.cards.includes(s.actionError) && m.status.includes(s.actionError) && s.visible, 'Enter on a vanished file: error row, window stays open', s.actionError ?? s)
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
m = await settled(metrics, (x) => x.h === 56)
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

// Inline flags (#60 to #64). The launcher shares this profile's history file,
// so nothing here depends on it, and no action runs (none is recorded).
await p.key('Escape')
await p.until((x) => x.text === '' && !x.expanded, 'cleared')
const chipTexts = () =>
  p.eval(`[...document.querySelectorAll('.chip-row > span')].map((chip) => chip.textContent)`)
await p.type('report :type pdf ')
s = await p.until((x) => !x.pending && x.chips.length === 1 && x.rowsRevision === x.revision, 'the flag chipped')
check(s.text === 'report ' && s.chips[0] === ':type pdf', 'a finished flag becomes a chip', s)
check((await chipTexts())[0] === ':typepdf', 'the chip shows its name and value', await chipTexts())
check(s.rows.length > 0 && s.rows.every((path) => path.endsWith('.pdf')), 'the filter applies: pdf files only', s.rows)
const bar = await p.eval(`document.getElementById('compass-input').closest('.h-bar').getBoundingClientRect().height`)
check(bar === 56, 'the bar stays 56 px with a chip', bar)
await p.eval(`document.getElementById('compass-input').setSelectionRange(0, 0)`)
await sleep(100)
await p.key('Backspace')
s = await p.until((x) => !x.parsing && x.chips.length === 0, 'the chip back as text')
check(s.text === ':type pdf report ', 'Backspace at the start turns the chip back into text', s.text)
await p.key('Escape')
await p.until((x) => x.text === '' && x.chips.length === 0, 'cleared')

// Many chips: the older ones collapse into "+N", the newest stays in reach and
// the text keeps its room (issue #69).
await p.set(':kind file :type txt :type pdf :size >1KB :modified >2026-01-01 notes')
s = await p.until((x) => !x.parsing && x.chips.length === 5, 'five chips')
const chipBar = await p.eval(`(() => ({
  more: document.querySelector('.chip-row > button')?.textContent ?? null,
  shown: [...document.querySelectorAll('.chip-row > span')].map((chip) => chip.textContent),
  input: document.getElementById('compass-input').getBoundingClientRect().width,
}))()`)
check(
  /^\+\d$/.test(chipBar.more ?? '') && chipBar.shown.at(-1)?.startsWith(':modified') && chipBar.input > 300,
  'older chips collapse into +N, the newest stays and the text keeps its room',
  chipBar,
)
const popover = () =>
  p.eval(`(() => { const list = document.getElementById('compass-more-chips'); return list === null ? null : {
    items: [...list.querySelectorAll('li')].map((item) => item.textContent),
    focus: document.activeElement?.id || document.activeElement?.getAttribute('aria-label') || null,
  } })()`)
// By mouse: a click lists the collapsed chips; Esc closes the list, not the query.
await p.eval(`document.querySelector('.chip-row > button').click()`)
await sleep(100)
let list = await popover()
check(list?.items.length === 4 && list.items[0].startsWith(':kind') && list.focus === 'compass-input', '+N lists the hidden chips, the focus stays in the text', list)
await p.key('Escape')
await sleep(100)
s = await p.state()
check((await popover()) === null && s.chips.length === 5, 'Esc closes the list and keeps the query', s.chips)
// By keyboard: ← from the start of the text walks the chips (the newest first,
// then "+N"), Enter on "+N" opens its list, Delete removes, Esc goes back.
const focused = () => p.eval(`document.activeElement?.id || document.activeElement?.getAttribute('aria-label') || null`)
await p.eval(`document.getElementById('compass-input').setSelectionRange(0, 0)`)
await p.key('ArrowLeft')
await sleep(50)
check((await focused()) === 'Remove :modified >2026-01-01', '← at the start moves to the newest chip', await focused())
await p.key('ArrowLeft')
await sleep(50)
check((await focused()) === '4 more filters', '← again reaches +N', await focused())
await p.key('Enter')
await sleep(100)
list = await popover()
check(list?.focus === 'Remove :kind file', 'Enter on +N opens its list on the first chip', list)
await p.key('ArrowDown')
await sleep(50)
check((await popover())?.focus === 'Remove :type txt', '↓ moves to the next', (await popover())?.focus)
await p.key('Delete')
s = await p.until((x) => !x.parsing && x.chips.length === 4, 'a chip removed from the list')
check(!s.chips.includes(':type txt') && (await popover())?.focus === 'Remove :type pdf', 'Delete removes it and the focus stays in the list', { chips: s.chips, list: await popover() })
await p.key('Escape')
await sleep(100)
check((await popover()) === null && (await focused()) === '3 more filters', 'Esc closes the list, back on +N', await focused())
await p.key('ArrowRight')
await sleep(50)
await p.key('Delete')
s = await p.until((x) => !x.parsing && x.chips.length === 3, 'the newest chip removed')
check(!s.chips.includes(':modified >2026-01-01') && (await focused()) === 'compass-input', 'Delete on the newest chip removes it and returns to the text', { chips: s.chips, focus: await focused() })
await p.key('Escape')
await p.until((x) => x.text === '' && x.chips.length === 0, 'cleared')
// A list taller than the window scrolls inside it (issue #69).
await p.set(['txt', 'pdf', 'png', 'jpg', 'zip', 'docx', 'xlsx', 'pptx', 'csv', 'md', 'rs', 'ts', 'json', 'toml'].map((t) => `:type ${t}`).join(' ') + ' notes')
await p.until((x) => !x.parsing && x.chips.length === 14, 'fourteen chips')
await p.eval(`document.querySelector('.chip-row > button').click()`)
await sleep(100)
const tall = await p.eval(`(() => { const l = document.getElementById('compass-more-chips'); return { bottom: l.getBoundingClientRect().bottom, window: innerHeight, scrolls: l.scrollHeight > l.clientHeight } })()`)
check(tall.bottom <= tall.window && tall.scrolls, 'a long list stays inside the window and scrolls', tall)
await p.key('Escape')
await p.key('Escape')
await p.until((x) => x.text === '' && x.chips.length === 0, 'cleared')

await p.type('report :ty')
s = await p.until((x) => !x.parsing && x.ghost !== null, 'a completion')
check(s.ghost === 'pe ', 'a flag name is completed', s.ghost)
await p.key('Tab')
s = await p.until((x) => !x.parsing && x.text === 'report :type ', 'the completion accepted')
check(s.chips.length === 0, 'a value flag without its value stays text')
await p.key('Escape')

await p.type('report :typ')
s = await p.until((x) => !x.pending && x.rowsRevision === x.revision, 'a draft')
check(s.status === 'ok' && s.rows.length > 0, 'a draft flag leaves the search on the rest', s)
await p.type(' ')
s = await p.until((x) => !x.pending && x.status === 'invalid', 'the finished draft refused')
const errorRow = (x) => x.notices.find((notice) => notice.kind === 'error')?.message ?? ''
check(/not a flag/.test(errorRow(s)), 'once finished, an unknown flag shows why in an error row', s.notices)
check(s.stale && s.rows.length > 0 && s.selected === -1, 'the earlier rows stay, stale, with nothing selected', s)
m = await metrics()
check(/not a flag/.test(m.status ?? ''), 'the error is announced by the status region', m.status)
await p.key('ArrowDown')
s = await p.state()
check(s.selected === 0, 'an arrow selects a stale row again', s.selected)
await p.key('Escape')
await p.type('x :size >1XB')
s = await p.until((x) => !x.pending && x.status === 'invalid', 'the pause settles the draft', 4000)
check(/unknown size unit/.test(errorRow(s)), 'after a pause an invalid value shows why', s.notices)
await p.key('Escape')

await p.type('notepad :kind dir ')
s = await p.until((x) => !x.pending && x.chips.length === 1 && x.rowsRevision === x.revision, 'folders only')
check(!s.rows.some((path) => path.startsWith('shell:AppsFolder')), 'apps step aside for :kind dir', s.rows)
await p.key('Escape')
await p.type('notepad :kind app ')
s = await p.until((x) => !x.pending && x.chips.length === 1 && x.rowsRevision === x.revision, 'apps')
check(s.rows[0] === app, ':kind app keeps the app', s.rows)
await p.key('Escape')

if (process.argv[2]) await p.shot(process.argv[2])
p.close()
finish()
