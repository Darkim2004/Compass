import { existsSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { connect, check, finish, runPowerShell, sleep, FIXTURE } from './lib.mjs'

const FILE = join(process.env.APPDATA ?? '', 'Compass', 'ui-settings.json')
const original = existsSync(FILE) ? readFileSync(FILE, 'utf8') : null
const { open_key: _o, open_folder_key: _f, copy_path_key: _c, ...others } = original === null ? {} : JSON.parse(original)
const notes = join(FIXTURE, 'Documents', 'notes.txt')
const DEFAULTS = 'Enter,Control+Enter,Control+Shift+C'
const REMAPPED = { open_key: 'Shift+Enter', open_folder_key: 'Alt+Down', copy_path_key: 'Ctrl+Tab' }
const LONGEST = {
  open_key: 'Ctrl+Alt+Shift+NumpadMultiply',
  open_folder_key: 'Ctrl+Alt+Shift+NumpadSubtract',
  copy_path_key: 'Ctrl+Alt+Shift+NumpadDecimal',
}
const MODIFIERS = { alt: 1, ctrl: 2, shift: 8 }
const ps = (script) => runPowerShell(script, `PowerShell ${script.slice(0, 60)}`)

const p = await connect()

async function press(code, keyCode, { key = code, modifiers = [] } = {}) {
  const base = { key, code, windowsVirtualKeyCode: keyCode, modifiers: modifiers.reduce((all, name) => all | MODIFIERS[name], 0) }
  await p.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', ...base })
  await p.send('Input.dispatchKeyEvent', { type: 'keyUp', ...base })
}

const footer = () =>
  p.eval(`[...document.querySelectorAll('.footer-action')].map((b) => ({
    shortcut: b.getAttribute('aria-keyshortcuts'),
    caps: [...b.querySelectorAll('kbd')].map((k) => k.textContent || k.querySelector('svg')?.getAttribute('aria-label')).join(' '),
    taken: b.getAttribute('aria-describedby') === null ? null : document.getElementById(b.getAttribute('aria-describedby'))?.textContent ?? null,
  }))`)

async function select(text) {
  p.show()
  await sleep(300)
  await p.set('')
  const s = await p.set(text)
  if (s.rows[s.selected] !== notes) throw new Error('notes.txt is not selected: ' + JSON.stringify(s.rows.slice(0, 3)))
  return s
}

async function footerReads(expected) {
  let read = []
  for (let i = 0; i < 40; i++) {
    read = await footer()
    if (read.map((b) => b.shortcut).join() === expected) break
    await sleep(250)
  }
  return read
}

async function focusChip() {
  await p.eval(`document.getElementById('compass-input').setSelectionRange(0, 0)`)
  await press('ArrowLeft', 37)
  return p.eval(`document.activeElement?.dataset.chip ?? null`)
}

const processIds = () => new Set(ps('Get-Process | ForEach-Object { $_.Id }').split(/\r?\n/).filter(Boolean))
const titled = () =>
  ps(`Get-Process | Where-Object { $_.MainWindowTitle -like '*notes.txt*' -or $_.MainWindowTitle -like 'notes *' } | ForEach-Object { $_.Id }`)
    .split(/\r?\n/)
    .filter(Boolean)

const fits = () =>
  p.eval(`(() => {
    const bar = document.querySelector('.footer-surface').getBoundingClientRect()
    return [...document.querySelectorAll('.footer-action kbd')].every((k) => {
      const r = k.getBoundingClientRect()
      return r.left >= bar.left && r.right <= bar.right && r.width > 0
    }) && [...document.querySelectorAll('.footer-action')].every((b) => b.getBoundingClientRect().right <= bar.right)
  })()`)

const baseline = await select('notes.txt').then(footer)
console.log('     footer with your settings:', JSON.stringify(baseline))
try {
  writeFileSync(FILE, JSON.stringify(others, null, 2))
  await select('notes.txt')
  const before = await footerReads(DEFAULTS)
  check(before.map((b) => b.shortcut).join() === DEFAULTS, 'without the key fields the footer names the default keys', before)

  writeFileSync(FILE, JSON.stringify({ ...others, ...LONGEST }, null, 2))
  await select('notes.txt')
  const LONG_SHORTCUTS = 'Control+Alt+Shift+NumpadMultiply,Control+Alt+Shift+NumpadSubtract,Control+Alt+Shift+NumpadDecimal'
  const long = await footerReads(LONG_SHORTCUTS)
  const fitted = await fits()
  check(long.map((b) => b.shortcut).join() === LONG_SHORTCUTS && fitted, 'the longest keys keep every action and keycap inside the footer', { fitted, long })

  writeFileSync(FILE, JSON.stringify({ ...others, ...REMAPPED }, null, 2))
  let s = await select('notes.txt')
  const after = await footerReads('Shift+Enter,Alt+ArrowDown,Control+Tab')
  check(
    after.map((b) => b.shortcut).join() === 'Shift+Enter,Alt+ArrowDown,Control+Tab',
    'a hand edit of the keys changes what the footer names',
    after,
  )
  check(after[0]?.caps === 'Shift Enter', 'the footer draws Shift+Enter as keycaps', after[0]?.caps)

  const selected = s.selected
  await press('Enter', 13)
  await sleep(500)
  s = await p.state()
  check(s.visible && s.actionError === null, 'plain Enter no longer opens once Open is remapped', s.actionError)

  const folders = () => ps(`(New-Object -ComObject Shell.Application).Windows() | ForEach-Object { $_.LocationURL }`)
  const hadFolder = folders().includes('ui-test/fixture/Documents')
  await press('ArrowDown', 40, { modifiers: ['alt'] })
  s = await p.until((x) => !x.visible || x.actionError !== null || x.selected !== selected, 'Alt+Down')
  check(!s.visible && s.actionError === null && s.selected === selected, 'Alt+Down, set as Open folder, opens the folder instead of moving in the list', { error: s.actionError, selected: [selected, s.selected] })
  let shown = false
  for (let i = 0; i < 40 && !shown; i++) {
    await sleep(250)
    shown = folders().includes('ui-test/fixture/Documents')
  }
  check(shown, 'Explorer shows the folder', shown)
  if (!hadFolder) ps(`(New-Object -ComObject Shell.Application).Windows() | Where-Object { $_.LocationURL -like '*ui-test/fixture/Documents*' } | ForEach-Object { $_.Quit() }`)
  await select('notes.txt')

  await p.set('')
  await p.type('notes :type txt ')
  s = await p.until((x) => !x.pending && x.chips.length === 1 && x.rows[x.selected] === notes, 'the flag chipped with notes.txt selected')
  let chip = await focusChip()
  check(chip !== null, 'the chip takes the focus', chip)
  await press('Enter', 13)
  s = await p.until((x) => x.chips.length === 0, 'the chip removed')
  check(s.visible && s.chips.length === 0, 'plain Enter on a focused chip still removes it', s.chips)

  await p.type(':type txt ')
  s = await p.until((x) => !x.pending && x.chips.length === 1 && x.rows[x.selected] === notes, 'the flag chipped again')
  chip = await focusChip()
  check(chip !== null, 'the chip takes the focus again', chip)
  const running = processIds()
  await press('Enter', 13, { modifiers: ['shift'] })
  s = await p.until((x) => !x.visible || x.actionError !== null, 'Shift+Enter from the chip')
  check(!s.visible && s.actionError === null && s.chips.length === 1, 'Shift+Enter on a focused chip opens the selected file and keeps the chip', { error: s.actionError, chips: s.chips })
  let fresh = []
  for (let i = 0; i < 40 && fresh.length === 0; i++) {
    await sleep(250)
    fresh = titled().filter((id) => !running.has(id))
  }
  for (const id of fresh) ps(`$p = Get-Process -Id ${id} -ErrorAction SilentlyContinue; if ($p) { [void]$p.CloseMainWindow() }`)

  const formats = ps(`Add-Type -AssemblyName System.Windows.Forms; ([System.Windows.Forms.Clipboard]::GetDataObject().GetFormats() -join ',')`)
  const textOnly = formats === '' || formats.split(',').every((f) => /Text|Locale|OEM|^System\.String$|^CanIncludeInClipboardHistory$|^CanUploadToCloudClipboard$/i.test(f))
  if (textOnly) {
    const kept = ps(`[Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes([string](Get-Clipboard -Raw)))`)
    try {
      await select('notes.txt')
      await press('Tab', 9, { modifiers: ['ctrl'] })
      s = await p.until((x) => !x.visible || x.actionError !== null, 'copy path by Ctrl+Tab')
      const copied = ps('Get-Clipboard -Raw')
      check(copied === notes && !s.visible && s.actionError === null, 'Ctrl+Tab, set as Copy path, copies the path', { copied, error: s.actionError })
    } finally {
      if (kept === '') ps(`Add-Type -AssemblyName System.Windows.Forms; [System.Windows.Forms.Clipboard]::Clear()`)
      else ps(`Set-Clipboard -Value ([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('${kept}')))`)
    }
  } else {
    console.log('skip Ctrl+Tab copy: the clipboard holds', formats)
  }
} finally {
  if (original === null) rmSync(FILE, { force: true })
  else writeFileSync(FILE, original)
  p.show()
  await sleep(300)
  await p.set('x')
  await press('Escape', 27)
  await p.until((x) => x.chips.length === 0 && x.text === '', 'the text and the chips cleared for the next script')
}

await select('notes.txt')
const expected = baseline.map((b) => b.shortcut).join()
const restored = await footerReads(expected)
check(restored.map((b) => b.shortcut).join() === expected, 'your own file brings your keys back', restored)
console.log('     taken keys:', JSON.stringify(restored.filter((b) => b.taken !== null)))
p.close()
finish()
setTimeout(() => process.exit(), 200)
