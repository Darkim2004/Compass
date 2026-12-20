import { connect, check, finish, runPowerShell, sleep, FIXTURE, TEST } from './lib.mjs'
import { existsSync, readFileSync } from 'node:fs'
import { join } from 'node:path'

const readOrNull = (file) => (file && existsSync(file) ? readFileSync(file) : null)
const HISTORY = join(TEST, 'ui-history.json')
const OPENED = `${HISTORY}.opened.json`
const personal = process.env.LOCALAPPDATA ? join(process.env.LOCALAPPDATA, 'Compass', 'ui-history.json') : null
const personalOpened = process.env.LOCALAPPDATA ? join(process.env.LOCALAPPDATA, 'Compass', 'ui-opened.json') : null
const personalBefore = readOrNull(personal)
const personalOpenedBefore = readOrNull(personalOpened)
const picksOf = (path) =>
  (JSON.parse(readOrNull(OPENED) ?? '{}').items ?? [])
    .find((used) => used.item?.path?.toLowerCase() === path.toLowerCase())
    ?.picks?.map((pick) => pick.query) ?? []
const typesUsed = () => JSON.parse(readOrNull(HISTORY) ?? '{}').values?.type ?? []
const timesUsed = (value) => typesUsed().find((used) => used.value === value)?.count ?? 0
const historyOn = () => {
  const settings = readOrNull(process.env.APPDATA && join(process.env.APPDATA, 'Compass', 'ui-settings.json'))
  try {
    return JSON.parse(settings)?.history !== false
  } catch {
    return true
  }
}

const ps = (script) => runPowerShell(script, `PowerShell ${script.slice(0, 60)}`)
const p = await connect()
const notes = join(FIXTURE, 'Documents', 'notes.txt')
const select = async (query = 'notes.txt') => {
  p.show()
  await sleep(300)
  await p.set('')
  const s = await p.set(query)
  if (s.rows[s.selected] !== notes) throw new Error('notes.txt is not selected: ' + JSON.stringify(s.rows.slice(0, 3)))
}
const ghostAfter = async (text) => {
  p.show()
  await sleep(300)
  await p.set('')
  await p.type(text)
  const s = await p.until((x) => !x.parsing && x.text === text && x.ghost !== null, `the completion of "${text}"`)
  await p.key('Escape')
  return s.ghost
}

{
  p.show()
  await sleep(300)
  await p.set('')
  let s = await p.set('2*21')
  s = await p.until((x) => !x.parsing && x.text === '2*21' && x.ghost !== null, 'the answer of 2*21')
  check(s.ghost === ' = 42' && s.view === 'results', 'an expression shows its answer beside the search, which runs as typed', { ghost: s.ghost, view: s.view })
  await p.key('ArrowLeft')
  await p.key('ArrowLeft')
  await sleep(100)
  const at = await p.eval(`document.getElementById('compass-input').selectionStart`)
  s = await p.state()
  check(at === 2 && s.ghost === ' = 42', 'the answer stays with the caret inside the text', { at, ghost: s.ghost })
  await p.key('Tab')
  s = await p.until((x) => !x.parsing && x.text === '42', 'Tab on the answer')
  check(s.text === '42', 'Tab puts the answer in the box', { text: s.text })
  await p.set('')
  s = await p.set('3*7=')
  s = await p.until((x) => !x.parsing && x.text === '3*7=' && x.ghost !== null, 'the answer of 3*7=')
  check(s.ghost === ' 21' && s.view === 'bar', 'a calculation alone searches nothing and shows its answer in the bar', { ghost: s.ghost, view: s.view })
  await p.set('')
}

const formats = ps(`Add-Type -AssemblyName System.Windows.Forms; ([System.Windows.Forms.Clipboard]::GetDataObject().GetFormats() -join ',')`)
const textOnly = formats === '' || formats.split(',').every((f) => /Text|Locale|OEM|^System\.String$|^CanIncludeInClipboardHistory$|^CanUploadToCloudClipboard$/i.test(f))
if (textOnly) {
  const before = ps(`[Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes([string](Get-Clipboard -Raw)))`)
  try {
    await select()
    await p.key('c', { ctrl: true, shift: true })
    let s = await p.until((x) => !x.visible || x.actionError !== null, 'copy path')
    let copied = ps('Get-Clipboard -Raw')
    check(copied === notes && !s.visible && s.actionError === null, 'Ctrl+Shift+C copies the plain path and hides the window', { copied, s: s.actionError })

    ps(`Set-Clipboard -Value 'compass-check-sentinel'`)
    await select()
    const button = await p.eval(`(() => { const r = document.querySelector('button[aria-label="Copy path"]').getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + r.height / 2 } })()`)
    await p.mouse('mouseMoved', button.x, button.y)
    await p.mouse('mousePressed', button.x, button.y, { button: 'left', buttons: 1, clickCount: 1 })
    const focus = await p.eval(`document.activeElement?.id ?? null`)
    await p.mouse('mouseReleased', button.x, button.y, { button: 'left', buttons: 0, clickCount: 1 })
    s = await p.until((x) => !x.visible || x.actionError !== null, 'copy path by the footer')
    copied = ps('Get-Clipboard -Raw')
    check(copied === notes && !s.visible && s.actionError === null && focus === 'compass-input', 'a click on "Copy path" copies the path, hides the window and never takes the focus', { copied, focus, s: s.actionError })

    ps(`Set-Clipboard -Value 'compass-check-sentinel'`)
    p.show()
    await sleep(300)
    await p.set('')
    await p.type('2*21=')
    await p.key('Enter')
    s = await p.until((x) => !x.visible || x.actionError !== null, 'the Open key on a calculation')
    copied = ps('Get-Clipboard -Raw')
    check(copied === '42' && !s.visible && s.actionError === null, 'the Open key, pressed right after the "=", copies the answer and hides the window', { copied, s: s.actionError })
  } finally {
    if (before === '') ps(`Add-Type -AssemblyName System.Windows.Forms; [System.Windows.Forms.Clipboard]::Clear()`)
    else ps(`Set-Clipboard -Value ([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('${before}')))`)
  }
} else {
  console.log('skip the copies of the path and of an answer: the clipboard holds', formats)
}

const recording = historyOn()
if (!recording) console.log('skip the history round trip: the history is off in ui-settings.json')
const txtBefore = timesUsed('txt')
if (recording && typesUsed().length === 0) {
  const ghost = await ghostAfter('x :type t')
  check(ghost === 'if', 'with no history, :type t is completed with the first known extension', ghost)
}

const folders = () => ps(`(New-Object -ComObject Shell.Application).Windows() | ForEach-Object { $_.LocationURL }`)
const hadFolder = folders().includes('ui-test/fixture/Documents')
await select('notes :type txt')
await p.key('Enter', { ctrl: true })
let s = await p.until((x) => !x.visible || x.actionError !== null, 'reveal')
let opened = false
for (let i = 0; i < 40 && !opened; i++) {
  await sleep(250)
  opened = folders().includes('ui-test/fixture/Documents')
}
check(opened && !s.visible && s.actionError === null, 'Ctrl+Enter opens the folder in Explorer and hides the window', s.actionError)
const focused = ps(`(New-Object -ComObject Shell.Application).Windows() | Where-Object { $_.LocationURL -like '*ui-test/fixture/Documents*' } | ForEach-Object { ($_.Document.SelectedItems() | ForEach-Object { $_.Name }) -join ',' }`)
check(/^notes(\.txt)?$/.test(focused), 'the file is selected in that folder', focused)
if (!hadFolder) ps(`(New-Object -ComObject Shell.Application).Windows() | Where-Object { $_.LocationURL -like '*ui-test/fixture/Documents*' } | ForEach-Object { $_.Quit() }`)

if (recording) {
  let txtAfter = timesUsed('txt')
  for (let i = 0; i < 100 && txtAfter === txtBefore; i++) {
    await sleep(50)
    txtAfter = timesUsed('txt')
  }
  check(txtAfter === txtBefore + 1, 'the action records its :type value in the fixture history', { txtBefore, txtAfter })
  let picks = picksOf(notes)
  for (let i = 0; i < 100 && !picks.includes('notes'); i++) {
    await sleep(50)
    picks = picksOf(notes)
  }
  check(picks.includes('notes'), 'the action records the item with the plain query it was chosen for', picks)
  const ghost = await ghostAfter('x :type t')
  check(ghost === 'xt', 'the value used comes first in the completion', ghost)
}

const titled = () => ps(`Get-Process | Where-Object { $_.MainWindowTitle -like '*notes.txt*' -or $_.MainWindowTitle -like 'notes *' } | ForEach-Object { "$($_.Id):$($_.ProcessName):$($_.MainWindowTitle)" }`)
const before = titled()
await select()
await p.key('Enter')
s = await p.until((x) => !x.visible || x.actionError !== null, 'open')
let after = ''
for (let i = 0; i < 40 && (after === '' || after === before); i++) {
  await sleep(250)
  after = titled()
}
check(after !== before && !s.visible && s.actionError === null, 'Enter opens the file in its program and hides the window', { after, error: s.actionError })
console.log('     opened:', after)
const fresh = after.split(/\r?\n/).filter((l) => l && !before.split(/\r?\n/).includes(l)).map((l) => l.split(':')[0])
for (const id of fresh) ps(`$p = Get-Process -Id ${id} -ErrorAction SilentlyContinue; if ($p) { [void]$p.CloseMainWindow() }`)
const personalAfter = readOrNull(personal)
const untouched = personalBefore === null ? personalAfter === null : personalAfter !== null && personalBefore.equals(personalAfter)
check(untouched, "the developer's own history is left as it was", personal)
const personalOpenedAfter = readOrNull(personalOpened)
const openedUntouched =
  personalOpenedBefore === null ? personalOpenedAfter === null : personalOpenedAfter !== null && personalOpenedBefore.equals(personalOpenedAfter)
check(openedUntouched, "the developer's own opened items are left as they were", personalOpened)
p.close()
finish()
setTimeout(() => process.exit(), 200)
