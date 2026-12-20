import { existsSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { connect, check, finish, settled, sleep, until, TEST } from './lib.mjs'

const FILE = join(process.env.APPDATA ?? '', 'Compass', 'ui-settings.json')
const HISTORY = join(TEST, 'ui-history.json')
const OPENED = `${HISTORY}.opened.json`
const PERSONAL = process.env.LOCALAPPDATA ? join(process.env.LOCALAPPDATA, 'Compass', 'ui-history.json') : null
const PERSONAL_OPENED = process.env.LOCALAPPDATA ? join(process.env.LOCALAPPDATA, 'Compass', 'ui-opened.json') : null
const SHOTS = process.argv[2] ?? null
const original = existsSync(FILE) ? readFileSync(FILE, 'utf8') : null
const readOrNull = (file) => (file && existsSync(file) ? readFileSync(file) : null)
const same = (before, now) => (before === null ? now === null : now !== null && before.equals(now))
const personal = readOrNull(PERSONAL)
const personalOpened = readOrNull(PERSONAL_OPENED)
const saved = () => JSON.parse(readFileSync(FILE, 'utf8'))

const p = await connect()
const MODIFIERS = { alt: 1, ctrl: 2, win: 4, shift: 8 }
const CODES = { Enter: 13, Escape: 27, ArrowDown: 40, ArrowUp: 38, Backspace: 8, Tab: 9, KeyK: 75, Comma: 188 }

async function press(code, { key = code, text, modifiers = [] } = {}) {
  const base = {
    key,
    code,
    windowsVirtualKeyCode: CODES[code] ?? 0,
    modifiers: modifiers.reduce((all, name) => all | MODIFIERS[name], 0),
  }
  await p.send('Input.dispatchKeyEvent', text === undefined ? { type: 'rawKeyDown', ...base } : { type: 'keyDown', text, ...base })
  await p.send('Input.dispatchKeyEvent', { type: 'keyUp', ...base })
}

const read = () =>
  p.eval(`(() => {
    const switchOf = (id) => document.querySelector('[role=switch][aria-labelledby="' + id + '-label"]')
    return {
      h: innerHeight,
      title: document.querySelector('h1')?.textContent ?? null,
      categories: [...document.querySelectorAll('nav[aria-label="Settings categories"] button')].map((b) => b.id),
      focus: document.activeElement?.id || document.activeElement?.getAttribute('aria-labelledby') || document.activeElement?.tagName || null,
      theme: document.documentElement.dataset.theme ?? null,
      fuzzy: switchOf('fuzzy')?.getAttribute('aria-checked') ?? null,
      limit: document.querySelector('[role=spinbutton]')?.value ?? null,
      hotkey: document.querySelector('[aria-labelledby=hotkey-label]')?.textContent ?? null,
      input: document.getElementById('compass-input') !== null,
      gear: document.querySelector('button[aria-label=Settings]') !== null,
      update: document.querySelector('.update-button')?.getAttribute('aria-label') ?? null,
      clear: rowOf('clear'),
      check: rowOf('check'),
    }
    function rowOf(id) {
      const row = document.getElementById(id + '-label')?.closest('.setting-row')
      if (!row) return null
      const button = row.querySelector('button')
      return {
        label: button?.textContent ?? null,
        busy: button?.getAttribute('aria-busy') === 'true',
        disabled: button?.disabled ?? null,
        border: button ? getComputedStyle(button).borderTopWidth : null,
        color: button ? getComputedStyle(button).color : null,
        lines: [...row.querySelectorAll('.feedback-line')].map((line) => ({
          role: line.getAttribute('role'),
          text: line.textContent,
          icon: line.querySelector('svg') !== null,
        })),
      }
    }
  })()`)
const wait = (test, what, timeout = 4000) => until(read, test, what, timeout)
const click = (selector) => p.eval(`document.querySelector(${JSON.stringify(selector)}).click()`)
const handEdit = (change) => writeFileSync(FILE, JSON.stringify({ ...saved(), ...change }, null, 2))

const motion = () =>
  p.eval(`(() => {
    const surface = document.getElementById('root').firstElementChild
    const logo = document.querySelector('[data-logo]')
    const list = document.querySelector('[role=listbox]')
    const moving = (element) => element !== null && (element.getAnimations().length > 0 || /page-|-in\\b/.test(element.className))
    return {
      sameLogo: logo !== null && logo === window.__logo,
      still: !moving(surface) && !moving(logo),
      fromLeft: list?.closest('.page-back') != null,
    }
  })()`)

const pillFrames = (button) =>
  p.eval(`new Promise((resolve) => {
    const pill = document.querySelector('.segmented-pill')
    const seen = []
    const start = performance.now()
    const sample = () => {
      seen.push(getComputedStyle(pill).translate)
      if (performance.now() - start < 450) requestAnimationFrame(sample)
      else resolve(seen)
    }
    requestAnimationFrame(sample)
    document.querySelector(${JSON.stringify(button)}).click()
  })`)
const shot = async (name) => {
  if (SHOTS === null) return
  await sleep(350)
  await p.shot(join(SHOTS, `${name}.png`))
}

try {
  p.show()
  await sleep(300)
  await p.set('note')
  await p.until((x) => !x.pending && x.rowsRevision === x.revision, 'results for note')
  // Settings must slide the results in even after they collapsed and came back; a slow frame misses that, so again.
  await until(
    (ms) => p.eval(`window.__compass.replay(['', 'note']).then(() => document.querySelector('[role=listbox]')?.closest('.come-back') != null)`, ms),
    (cameBack) => cameBack,
    'results that came back while collapsing',
  )
  let s = await wait((x) => x.gear, 'the footer gear')
  check(s.gear, 'the footer has a settings gear')
  await p.eval(`void (window.__logo = document.querySelector('[data-logo]'))`)

  await click('button[aria-label=Settings]')
  s = await wait((x) => x.title === 'Settings' && x.categories.length === 3, 'the main settings page')
  check(!s.input, 'settings replace the search bar')
  let m = await motion()
  check(m.sameLogo && m.still, 'opening Settings keeps the mark and the surface still', m)
  s = await settled(read, (x) => x.h === 432)
  check(s.h === 432, 'settings keep the expanded height (432 px)', s.h)
  s = await wait((x) => x.focus === 'settings-general', 'the first category focused')
  check(s.focus === 'settings-general', 'the first category has the focus', s.focus)
  await shot(`main-${s.theme ?? 'system'}`)

  await press('ArrowDown')
  s = await wait((x) => x.focus === 'settings-search', 'the second category focused')
  check(s.focus === 'settings-search', 'ArrowDown moves to the next category', s.focus)
  await press('Enter', { text: '\r' })
  s = await wait((x) => x.title === 'Search & history', 'the search page')
  check(s.fuzzy !== null && s.limit !== null, 'the search page shows its controls', s)
  const lines = await p.eval(`[...document.querySelectorAll('.setting-row')].map((row) => getComputedStyle(row).borderTopWidth)`)
  check(
    lines.length === 6 && lines[0] === '0px' && lines.slice(1).every((width) => width === '1px'),
    'a line separates each setting from the one above it',
    lines,
  )
  await shot('search')

  const fuzzy = s.fuzzy
  await click('[role=switch][aria-labelledby=fuzzy-label]')
  s = await wait((x) => x.fuzzy !== fuzzy, 'the typo switch to turn')
  check(s.fuzzy !== fuzzy, 'a switch turns at once', s.fuzzy)

  await p.eval(`(() => {
    const input = document.querySelector('[role=spinbutton]')
    input.focus()
    const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set
    set.call(input, '3')
    input.dispatchEvent(new Event('input', { bubbles: true }))
  })()`)
  await press('Enter', { text: '\r' })
  s = await wait((x) => x.limit === '3', 'the limit to read 3')
  check(s.limit === '3', 'the stepper takes a typed number', s.limit)

  if (s.clear?.disabled) {
    await click('[role=switch][aria-labelledby=history-label]')
    s = await wait((x) => x.clear?.disabled === false, 'Clear history to be enabled')
  }
  check(s.clear?.label === 'Clear history' && s.clear.border === '1px', 'Clear history is a button in a box of its own', s.clear)
  const plainText = await p.eval(`getComputedStyle(document.body).color`)
  check(s.clear?.color !== plainText, 'Clear history is drawn in the error colour', [s.clear?.color, plainText])
  writeFileSync(HISTORY, JSON.stringify({ version: 1, values: {} }))
  writeFileSync(OPENED, JSON.stringify({ version: 1, items: [] }))
  await click('.setting-row:has(#clear-label) button')
  s = await wait((x) => x.clear?.label === 'Click again to clear', 'the confirmation')
  check(s.clear.lines.length === 0, 'the first click only asks for a second', s.clear)
  s = await wait((x) => x.clear?.label === 'Clear history', 'the confirmation to run out', 4500)
  check(s.clear.label === 'Clear history', 'the confirmation runs out after 3 s', s.clear)
  check(existsSync(HISTORY), 'the first click alone deletes nothing')
  await click('.setting-row:has(#clear-label) button')
  await wait((x) => x.clear?.label === 'Click again to clear', 'the confirmation again')
  await click('.setting-row:has(#clear-label) button')
  s = await wait((x) => x.clear?.lines.length === 1, 'the result of the clear')
  check(
    s.clear.lines[0].text === 'History cleared.' && s.clear.lines[0].role === 'status' && s.clear.lines[0].icon,
    'the second click clears and says so, with an icon',
    s.clear,
  )
  check(!existsSync(HISTORY) && !existsSync(OPENED), 'both history files are gone')
  check(same(personal, readOrNull(PERSONAL)), "the developer's own history is left as it was", PERSONAL)
  check(same(personalOpened, readOrNull(PERSONAL_OPENED)), "the developer's own opened items are left as they were", PERSONAL_OPENED)
  await shot('search-cleared')

  await press('Escape')
  s = await wait((x) => x.title === 'Settings', 'back to the main page')
  s = await wait((x) => x.focus === 'settings-search', 'the search category focused again')
  check(s.focus === 'settings-search', 'back returns the focus to the category left', s.focus)
  const after = await until(
    async () => saved(),
    (file) => file.limit === 3,
    'the settings file to hold the limit',
  )
  check(after.limit === 3 && after.fuzzy === (fuzzy !== 'true'), 'leaving the page saves its edits', after)

  await press('Escape')
  s = await wait((x) => x.input, 'the search bar again')
  m = await motion()
  check(m.sameLogo && m.still, 'going back keeps the mark and the surface still', m)
  check(m.fromLeft, 'the results come back from the left, as a settings page does', m)
  await sleep(200)
  s = await read()
  check(s.focus === 'compass-input', 'Esc on the main page returns to the search with the focus in the bar', s.focus)
  check(s.update === null, 'no update button while no update is ready', s.update)
  await press('Comma', { key: ',', modifiers: ['ctrl'] })
  s = await wait((x) => x.title === 'Settings', 'Settings from Ctrl+,')
  check(s.title === 'Settings', 'Ctrl+, opens Settings')
  await press('Escape')
  s = await wait((x) => x.input, 'the search bar after Ctrl+,')
  await p.set('')
  await p.set('note')
  const rows = await p.until((x) => !x.pending && x.rowsRevision === x.revision && x.query === 'note', 'results under the new limit')
  check(rows.rows.length <= 3, 'a new limit applies to the next search', rows.rows.length)

  handEdit({ theme: 'light' })
  s = await wait((x) => x.theme === 'light', 'the hand-edited theme', 4000).catch(() => null)
  check(s !== null, 'a hand edit applies while the search is shown, Settings closed', s ?? (await read()))

  await click('button[aria-label=Settings]')
  await wait((x) => x.title === 'Settings', 'the main page again')
  handEdit({ theme: 'system' })
  await sleep(1500)
  s = await read()
  check(s.theme === 'light', 'a hand edit waits while Settings is open', s.theme)
  await click('#settings-general')
  s = await wait((x) => x.title === 'General' && x.hotkey !== null, 'the general page')
  await shot('general')
  const reduced = await p.eval(`matchMedia('(prefers-reduced-motion: reduce)').matches`)
  await p.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'no-preference' }] })
  const frames = await pillFrames('[role=radiogroup][aria-labelledby=theme-label] button:nth-of-type(3)')
  await p.send('Emulation.setEmulatedMedia', { features: [] })
  check(new Set(frames).size > 2, `the theme pill slides to its choice (motion allowed${reduced ? ' by emulation' : ''})`, frames)
  s = await wait((x) => x.theme === 'dark', 'the dark theme preview')
  check(s.theme === 'dark', 'a theme previews at once', s.theme)
  await shot('general-dark')

  await click('[aria-labelledby=hotkey-label]')
  s = await wait((x) => x.hotkey === 'Press a shortcut', 'the hotkey field to listen')
  await sleep(300)
  await press('KeyK', { key: 'K', modifiers: ['ctrl', 'shift'] })
  s = await wait((x) => x.hotkey === 'CtrlShiftK', 'the new hotkey')
  check(s.hotkey === 'CtrlShiftK', 'a recorded chord becomes the hotkey', s.hotkey)
  const hotkey = await until(async () => saved(), (file) => file.hotkey === 'Ctrl+Shift+K', 'the saved hotkey')
  check(hotkey.hotkey === 'Ctrl+Shift+K', 'the hotkey is saved at once', hotkey.hotkey)

  await click('[aria-labelledby=hotkey-label]')
  await wait((x) => x.hotkey === 'Press a shortcut', 'the hotkey field to listen again')
  await sleep(300)
  await press('Backspace')
  s = await wait((x) => x.hotkey === 'AltSpace', 'the default hotkey')
  check(s.hotkey === 'AltSpace', 'Backspace restores Alt+Space', s.hotkey)

  await press('Escape')
  await wait((x) => x.title === 'Settings', 'back to the main page')
  const themed = await until(async () => saved(), (file) => file.theme === 'dark', 'the saved theme')
  check(themed.theme === 'dark', 'the theme is saved when the page is left', themed.theme)
  await shot('main-dark')
  await click('#settings-updates')
  s = await wait((x) => x.title === 'Updates & about' && x.check !== null, 'the updates page')
  await shot('updates-dark')
  if (s.check.label === 'Check now') {
    await click('.setting-row:has(#check-label) button')
    s = await wait((x) => x.check.busy || x.check.lines.length > 0, 'the check to start')
    check(s.check.busy || s.check.lines.length > 0, 'Check now turns into a spinner, or answers at once', s.check)
    s = await wait((x) => !x.check.busy && x.check.lines.length > 0, 'the outcome of the check', 60_000)
    check(s.check.lines.every((line) => line.icon), 'the outcome is said on the row, with an icon', s.check)
    console.log(`  (the check said: ${s.check.lines.map((line) => `${line.role}: ${line.text}`).join(' / ')})`)
    await press('Escape')
    await wait((x) => x.title === 'Settings', 'back to the main page')
    await click('#settings-updates')
    s = await wait((x) => x.title === 'Updates & about' && x.check !== null, 'the updates page again')
    const kept = s.check.lines.filter((line) => line.role === 'alert' || /latest version/.test(line.text))
    check(kept.length === 0, 'the outcome is gone once the page was left', s.check)
  } else {
    console.log(`  (skipped Check now: the button reads ${JSON.stringify(s.check.label)})`)
  }
  await press('Escape')
  await wait((x) => x.title === 'Settings', 'back to the main page')
} finally {
  if (original === null) rmSync(FILE, { force: true })
  else writeFileSync(FILE, original)
}

try {
  if (original !== null) {
    await press('Escape')
    await wait((x) => x.input && x.gear, 'the search, to open Settings again')
    await click('button[aria-label=Settings]')
    await wait((x) => x.title === 'Settings', 'the main page, to read the restored file')
  }
  await press('Escape')
  const s = await wait((x) => x.input, 'the search bar again')
  const theme = original === null ? 'system' : (JSON.parse(original).theme ?? 'system')
  check(s.input, 'Esc returns to the search')
  check(s.theme === (theme === 'system' ? null : theme), 'opening Settings applies the file as it is now', [s.theme, theme])
} finally {
  p.close()
}
finish()
