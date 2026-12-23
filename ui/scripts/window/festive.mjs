import { existsSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { connect, check, finish, runPowerShell, sleep, windowRect } from './lib.mjs'

const FILE = join(process.env.APPDATA ?? '', 'Compass', 'ui-settings.json')
const SHOTS = process.argv[2] ?? null
const EXPECT = process.env.FESTIVE_EXPECT ?? 'christmas'
const CHECKS = { christmas: checkChristmas, none: checkNone, alert: checkAlert, hidden: checkHidden }
if (!Object.hasOwn(CHECKS, EXPECT)) throw new Error(`FESTIVE_EXPECT must be christmas, none, alert or hidden, not ${EXPECT}`)
let base = {}
let backup = null
const BULBS = 12
const FLAKES = 28
const MOTION = { name: 'prefers-reduced-motion', value: 'no-preference' }
const LONGEST = {
  open_key: 'Ctrl+Alt+Shift+NumpadMultiply',
  open_folder_key: 'Ctrl+Alt+Shift+NumpadSubtract',
  copy_path_key: 'Ctrl+Alt+Shift+NumpadDecimal',
}

const p = await connect()

const look = () =>
  p.eval(`(() => {
    const shown = (name) => {
      const element = document.querySelector('[data-festive="' + name + '"]')
      if (element === null) return false
      const style = getComputedStyle(element)
      return style.display !== 'none' && style.visibility === 'visible'
    }
    const bulbs = [...document.querySelectorAll('.bulb')]
    return {
      season: document.documentElement.dataset.season ?? null,
      lights: shown('lights'),
      hat: shown('hat'),
      snow: shown('snow'),
      snowman: shown('snowman'),
      flakes: document.querySelectorAll('.flake').length,
      falling: document.getAnimations().filter((a) => a.animationName === 'flake-fall' && a.playState === 'running').length,
      levels: bulbs.map((b) => b.querySelector('.bulb-lit').style.opacity || '0').join(' '),
      turns: bulbs.map((b) => b.querySelector('.bulb-swing').style.rotate).join(' '),
    }
  })()`)

const allAt = (read, level) => read.levels === Array(BULBS).fill(level).join(' ')

async function settledLook(test, what, timeout = 3000) {
  const deadline = Date.now() + timeout
  let read
  do {
    read = await look()
    if (test(read)) return read
    await sleep(50)
  } while (Date.now() < deadline)
  throw new Error(`${what}: ${JSON.stringify(read)}`)
}

const ps = (script) => runPowerShell(script, `PowerShell ${script.slice(0, 60)}`)

async function hide() {
  await p.set('')
  for (let i = 0; i < 10 && (await p.state()).visible; i++) {
    await p.key('Escape')
    await sleep(300)
  }
  await p.until((x) => !x.visible, 'the window hidden')
}

async function show() {
  p.show()
  await p.until((x) => x.visible, 'the window shown')
}

async function shot(name) {
  if (SHOTS === null) return
  await sleep(400)
  const pid = ps(`(Get-Process compass-ui | Where-Object { $_.Path -like '*ui-test*' } | Select-Object -First 1).Id`)
  const { frame } = windowRect(Number(pid))
  const file = join(SHOTS, `${name}.png`)
  ps(`Add-Type -AssemblyName System.Drawing
    $b = New-Object System.Drawing.Bitmap ${frame.right - frame.left}, ${frame.bottom - frame.top}
    $g = [System.Drawing.Graphics]::FromImage($b)
    $g.CopyFromScreen(${frame.left}, ${frame.top}, 0, 0, $b.Size)
    $b.Save(${quoted(file)})`)
}

function quoted(text) {
  return `'${text.replaceAll("'", "''")}'`
}

function writeSettings(change) {
  writeFileSync(FILE, JSON.stringify({ ...base, ...change }, null, 2))
}

async function checkNone() {
  await p.set('')
  let s = await look()
  check(s.season === null, 'no season outside 22 to 28 December', s.season)
  check(!s.lights && !s.hat && !s.snow && s.flakes === 0, 'the bar shows no decoration', s)
  await p.set('note')
  await p.until((x) => x.view === 'results' && !x.pending, 'results for note')
  s = await look()
  check(!s.lights && !s.snowman && !s.hat, 'the results show no decoration', s)
  await p.set('')
}

const geometry = () =>
  p.eval(`(() => {
    const input = document.getElementById('compass-input')
    const style = getComputedStyle(input)
    const context = document.createElement('canvas').getContext('2d')
    context.font = style.font
    const metrics = context.measureText('H')
    const box = input.getBoundingClientRect()
    const line = metrics.fontBoundingBoxAscent + metrics.fontBoundingBoxDescent
    const baseline = box.top + (box.height - line) / 2 + metrics.fontBoundingBoxAscent
    const lights = document.querySelector('[data-festive="lights"]')
    return {
      capital: baseline - metrics.actualBoundingBoxAscent,
      glass: Math.max(...[...lights.querySelectorAll('.bulb-lit path')].map((e) => e.getBoundingClientRect().bottom)),
      under: Boolean(lights.compareDocumentPosition(input) & Node.DOCUMENT_POSITION_FOLLOWING),
    }
  })()`)

async function sweepLights() {
  const box = await p.eval(`(() => { const r = document.querySelector('[data-festive="lights"]').getBoundingClientRect(); return { left: r.left, top: r.top, width: r.width } })()`)
  for (let x = 10; x < box.width - 10; x += 12) {
    await p.mouse('mouseMoved', box.left + x, box.top + 12)
    await sleep(16)
  }
  await p.mouse('mouseMoved', box.left - 100, box.top + 40)
}

const footerBoxes = () =>
  p.eval(`[...document.querySelectorAll('.footer-action, .footer-action kbd')].map((e) => {
    const r = e.getBoundingClientRect()
    return [Math.round(r.left), Math.round(r.right)].join('-')
  }).join(' ')`)

async function checkChristmas() {
  const text = existsSync(FILE) ? readFileSync(FILE, 'utf8') : null
  base = text === null ? {} : JSON.parse(text)
  backup = { text }
  await p.send('Emulation.setEmulatedMedia', { features: [MOTION] })
  await p.set('')
  await hide()
  let s = await settledLook((x) => !x.snow && allAt(x, '0'), 'the hidden window at rest')
  await sleep(1500)
  let again = await look()
  check(again.levels === s.levels && again.turns === s.turns && again.falling === 0, 'nothing moves while the window is hidden', again)

  await show()
  s = await look()
  check(!allAt(s, '1'), 'the bulbs are not all lit as the window shows', s.levels)
  s = await settledLook((x) => allAt(x, '1'), 'the bulbs lit one by one')
  check(s.season === 'christmas', 'the season is Christmas', s.season)
  check(s.lights && s.hat && s.snow && !s.snowman, 'the bar shows the lights, the hat and the snow', s)
  check(s.flakes === FLAKES && s.falling === FLAKES, 'every flake falls', s)
  await shot('bar')
  again = await settledLook((x) => !allAt(x, '1'), 'the light patterns start', 4000)
  await sleep(1500)
  check((await look()).levels !== again.levels, 'the lights keep changing')

  const resting = (await look()).turns
  await sweepLights()
  check((await look()).turns !== resting, 'the pointer swings the bulbs')
  await settledLook((x) => x.turns === resting, 'the bulbs come to rest', 8000)
  check(true, 'the bulbs come to rest')

  await p.set('ÅÉÎ Ölk Ŀdh ÅÉÎ Ölk Ŀdh ÅÉÎ Ölk Ŀdh ÅÉÎ Ölk Ŀdh ÅÉÎ Ölk Ŀdh ÅÉÎ')
  await p.eval(`document.getElementById('compass-input').scrollLeft = 0`)
  const g = await geometry()
  check(g.glass <= g.capital && g.under, 'the bulbs end above the capitals and the text paints over the lights', g)
  await shot('bar-long')
  await p.set('')
  await p.set(':type txt ')
  await sleep(400)
  const chips = await p.state()
  s = await look()
  check(chips.chips.length > 0 && !s.snow && s.flakes === 0, 'a chip alone stops the snow', { chips: chips.chips, s })
  for (let i = 0; i < 5 && (await p.state()).chips.length > 0; i++) await p.key('Backspace')
  await p.set('')
  await settledLook((x) => x.snow, 'the snow back on the empty bar')

  await p.set('note')
  await p.until((x) => x.view === 'results' && !x.pending, 'results for note')
  s = await settledLook((x) => x.flakes === 0 && x.snowman, 'the results decorated')
  check(s.lights && s.hat && !s.snow, 'the results keep the lights, show the snowman and drop the snow', s)
  await shot('results')

  writeSettings(LONGEST)
  await sleep(1500)
  await p.set('notes.txt')
  await p.until((x) => x.view === 'results' && !x.pending, 'results for notes.txt')
  await p.eval(`(() => {
    const box = document.createElement('span')
    box.id = 'festive-update-stand-in'
    box.className = 'size-7 shrink-0'
    document.querySelector('.footer-surface > span:not(.snowman-room)').append(box)
  })()`)
  const decorated = await footerBoxes()
  const room = await p.eval(`document.querySelector('.snowman-room').getBoundingClientRect().width`)
  s = await look()
  check(s.snowman === room >= 32, 'the snowman shows only where the spacer has room for it', { room, snowman: s.snowman })
  await p.eval(`delete document.documentElement.dataset.season`)
  const plain = await footerBoxes()
  await p.eval(`document.documentElement.dataset.season = 'christmas'; document.getElementById('festive-update-stand-in').remove()`)
  check(decorated === plain, 'the longest keys and an update button keep the same boxes with the season', { decorated, plain })
  writeSettings({})
  await sleep(1500)

  await p.set('')
  const comma = { key: ',', code: 'Comma', windowsVirtualKeyCode: 188, modifiers: 2 }
  await p.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', ...comma })
  await p.send('Input.dispatchKeyEvent', { type: 'keyUp', ...comma })
  await sleep(600)
  s = await settledLook((x) => x.flakes === 0, 'Settings decorated')
  check(s.lights && s.hat && !s.snow, 'Settings keeps the lights and the hat only', s)
  await shot('settings')
  for (let i = 0; i < 20 && !(await p.eval(`document.getElementById('compass-input') !== null`)); i++) {
    await p.key('Escape')
    await sleep(300)
  }

  await p.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'reduce' }] })
  await hide()
  await show()
  await sleep(150)
  s = await look()
  await sleep(1500)
  again = await look()
  check(allAt(s, '1') && again.levels === s.levels, 'with reduced motion the bulbs are lit and still', { s, again })
  check(s.flakes === 0, 'with reduced motion no snow falls', s)
  await p.send('Emulation.setEmulatedMedia', { features: [MOTION, { name: 'forced-colors', value: 'active' }] })
  await sleep(400)
  s = await look()
  check(!s.lights && !s.hat && !s.snow, 'high contrast shows no decoration', s)
  await p.send('Emulation.setEmulatedMedia', { features: [MOTION] })

  writeSettings({ seasonal: false })
  s = await settledLook((x) => x.season === null, 'the switch turned off by hand', 5000)
  check(!s.lights && !s.hat && !s.snow && s.flakes === 0, 'turning the decorations off removes them', s)
  writeSettings({ seasonal: true })
  s = await settledLook((x) => x.season === 'christmas' && x.snow, 'the switch turned on by hand', 5000)
  check(s.lights && s.hat, 'turning them on mid-show brings them back', s)

  for (const theme of ['light', 'dark']) {
    writeSettings({ theme })
    await sleep(1500)
    await p.set('')
    await sleep(2000)
    await shot(`bar-${theme}`)
    await p.set('note')
    await p.until((x) => x.view === 'results' && !x.pending, 'results for note')
    await shot(`results-${theme}`)
  }
  writeSettings({})
  await sleep(1500)
}

async function checkHidden() {
  const resting = (x) => x.season === 'christmas' && x.falling === 0 && x.flakes === 0 && allAt(x, '0')
  const s = await settledLook(resting, 'nothing running in a launcher started hidden')
  await sleep(1500)
  const again = await look()
  check(resting(again) && again.turns === s.turns, 'a launcher started hidden animates nothing', again)
  await show()
  await settledLook((x) => allAt(x, '1') && x.snow, 'the look after the first show')
  check(true, 'its first show lights the bulbs and starts the snow')
  await hide()
}

async function checkAlert() {
  await hide()
  await show()
  await p.set('notes again')
  await p.until((x) => x.view === 'alert', 'the fatal screen', 8000)
  const s = await settledLook((x) => x.flakes === 0, 'the fatal screen decorated')
  check(s.season === 'christmas', 'the season is Christmas', s.season)
  check(s.lights && s.hat && !s.snow, 'the fatal screen keeps the lights and the hat only', s)
  await shot('alert')
}

try {
  await CHECKS[EXPECT]()
} finally {
  if (backup !== null) {
    if (backup.text === null) rmSync(FILE, { force: true })
    else writeFileSync(FILE, backup.text)
  }
  await p.send('Emulation.setEmulatedMedia', { features: [] }).catch(() => {})
}
p.close()
finish()
setTimeout(() => process.exit(), 200)
