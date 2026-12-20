import { existsSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { connect, check, finish, runPowerShell, sleep, windowRect } from './lib.mjs'

const FILE = join(process.env.APPDATA ?? '', 'Compass', 'ui-settings.json')
const SHOTS = process.argv[2] ?? null
const EXPECT = process.env.FESTIVE_EXPECT ?? 'christmas'
const CHECKS = { christmas: checkChristmas, none: checkNone, alert: checkAlert }
if (!Object.hasOwn(CHECKS, EXPECT)) throw new Error(`FESTIVE_EXPECT must be christmas, none or alert, not ${EXPECT}`)
let base = {}
let backup = null
const BULBS = 9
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
      if (element === null) return null
      const style = getComputedStyle(element)
      return style.display !== 'none' && style.visibility === 'visible' && Number(style.opacity) > 0
    }
    return {
      season: document.documentElement.dataset.season ?? null,
      lights: shown('lights'),
      logo: shown('logo'),
      bar: shown('bar-snow'),
      footer: shown('footer-snow'),
      snowman: shown('snowman'),
      playing: document.getAnimations().filter((a) => a.animationName === 'bulb-on').length,
      starts: window.__festiveStarts ?? 0,
      dim: [...document.querySelectorAll('.bulb-glass')].filter((b) => getComputedStyle(b).opacity !== '1').length,
    }
  })()`)

async function settledLook(test, what, timeout = 3000) {
  const deadline = Date.now() + timeout
  let read
  do {
    read = await look()
    if (test(read)) return read
    await sleep(100)
  } while (Date.now() < deadline)
  throw new Error(`${what}: ${JSON.stringify(read)}`)
}

const ps = (script) => runPowerShell(script, `PowerShell ${script.slice(0, 60)}`)

async function hideAndShow() {
  await p.set('')
  for (let i = 0; i < 10 && (await p.state()).visible; i++) {
    await p.key('Escape')
    await sleep(300)
  }
  await p.until((x) => !x.visible, 'the window hidden')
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
  check(!s.lights && !s.logo && !s.bar, 'the bar shows no decoration', s)
  s = await p.set('note')
  await p.until((x) => x.view === 'results' && !x.pending, 'results for note')
  s = await look()
  check(!s.footer && !s.snowman && !s.lights, 'the results show no decoration', s)
  await p.set('')
}

async function inkTop() {
  return p.eval(`(() => {
    const input = document.getElementById('compass-input')
    const style = getComputedStyle(input)
    const context = document.createElement('canvas').getContext('2d')
    context.font = style.font
    const metrics = context.measureText(input.value)
    const box = input.getBoundingClientRect()
    const top = box.top + parseFloat(style.paddingTop) + parseFloat(style.borderTopWidth)
    const height = box.height - parseFloat(style.paddingTop) - parseFloat(style.paddingBottom) - parseFloat(style.borderTopWidth) - parseFloat(style.borderBottomWidth)
    const line = metrics.fontBoundingBoxAscent + metrics.fontBoundingBoxDescent
    const baseline = top + (height - line) / 2 + metrics.fontBoundingBoxAscent
    const glow = Math.max(...[...document.querySelectorAll('.bulb-glow, .bulb-glass, .festive-wire')].map((e) => e.getBoundingClientRect().bottom))
    const lights = document.querySelector('[data-festive="lights"]').getBoundingClientRect()
    const chips = [...document.querySelectorAll('[data-chip]')].map((c) => c.getBoundingClientRect())
    return {
      ink: baseline - metrics.actualBoundingBoxAscent,
      glow,
      lightsLeft: lights.left,
      chipsClear: chips.every((c) => c.right <= lights.left || c.top >= glow),
    }
  })()`)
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
  await p.eval(`window.__festiveStarts = 0
    if (!window.__festiveListening) {
      window.__festiveListening = true
      document.addEventListener('animationstart', (event) => { if (event.animationName === 'bulb-on') window.__festiveStarts++ }, true)
    }`)
  await p.set('')
  let s = await settledLook((x) => x.bar && x.playing === 0, 'the bar decorated')
  check(s.season === 'christmas', 'the season is Christmas', s.season)
  check(s.lights && s.logo && s.bar && s.footer === null, 'the bar shows the lights, the snow on the mark and the snow along its edge', s)
  await shot('bar')

  await sleep(1000)
  await p.eval('window.__festiveStarts = 0')
  await hideAndShow()
  s = await settledLook((x) => x.starts >= BULBS && x.playing === 0, 'the bulbs lit after a show', 2000)
  check(s.starts === BULBS && s.dim === 0, 'a show lights every bulb once and leaves them lit and still', s)
  await hideAndShow()
  s = await settledLook((x) => x.starts >= 2 * BULBS && x.playing === 0, 'the bulbs lit after a second show', 2000)
  check(s.starts === 2 * BULBS && s.dim === 0, 'the next show lights them again', s)

  await p.set('ÅÉÎ Ölk Ŀdh ÅÉÎ Ölk Ŀdh ÅÉÎ Ölk Ŀdh ÅÉÎ Ölk Ŀdh ÅÉÎ Ölk Ŀdh ÅÉÎ')
  await p.eval(`document.getElementById('compass-input').scrollLeft = 0`)
  const geometry = await inkTop()
  check(geometry.glow <= geometry.ink, 'the bulbs and their glow end above the tallest letters of the bar', geometry)
  await shot('bar-long')
  await p.set('note :type txt :in C:\\ ')
  await sleep(300)
  check((await inkTop()).chipsClear, 'the chips stay clear of the lights')
  await p.set('')

  s = await p.set('note')
  await p.until((x) => x.view === 'results' && !x.pending, 'results for note')
  s = await settledLook((x) => !x.bar && x.footer, 'the results decorated')
  check(s.lights && s.logo && s.footer && s.snowman && !s.bar, 'the results keep the lights, move the snow to the bottom edge and show the snowman', s)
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
  s = await settledLook((x) => !x.bar, 'Settings decorated')
  const row = await p.eval(`document.querySelector('[data-festive="footer-snow"]') === null`)
  check(s.lights && s.logo && !s.bar && row, 'Settings keeps the lights and the snow on the mark only', s)
  await shot('settings')
  for (let i = 0; i < 20 && !(await p.eval(`document.getElementById('compass-input') !== null`)); i++) {
    await p.key('Escape')
    await sleep(300)
  }

  await p.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'reduce' }] })
  const before = (await look()).starts
  await hideAndShow()
  await sleep(150)
  s = await look()
  check(s.starts === before && s.playing === 0 && s.dim === 0, 'with reduced motion the bulbs are simply lit', s)
  await p.send('Emulation.setEmulatedMedia', { features: [MOTION, { name: 'forced-colors', value: 'active' }] })
  s = await p.set('note').then(look)
  check(!s.lights && !s.logo && !s.bar && !s.footer && !s.snowman, 'high contrast shows no decoration', s)
  await p.send('Emulation.setEmulatedMedia', { features: [MOTION] })
  await p.set('')

  writeSettings({ seasonal: false })
  s = await settledLook((x) => x.season === null, 'the switch turned off by hand', 5000)
  check(!s.lights && !s.logo && !s.bar, 'turning the decorations off hides them', s)
  writeSettings({ seasonal: true })
  s = await settledLook((x) => x.season === 'christmas' && x.bar, 'the switch turned on by hand', 5000)
  check(s.lights && s.playing === 0 && s.dim === 0, 'turning them on mid-show shows the lights lit, without playing', s)

  for (const theme of ['light', 'dark']) {
    writeSettings({ theme })
    await sleep(1500)
    await p.set('')
    await shot(`bar-${theme}`)
    await p.set('note')
    await p.until((x) => x.view === 'results' && !x.pending, 'results for note')
    await shot(`results-${theme}`)
  }
  writeSettings({})
  await sleep(1500)
}

async function checkAlert() {
  await hideAndShow()
  await p.set('notes again')
  await p.until((x) => x.view === 'alert', 'the fatal screen', 8000)
  const s = await settledLook((x) => !x.bar, 'the fatal screen decorated')
  check(s.season === 'christmas', 'the season is Christmas', s.season)
  check(s.lights && s.logo && !s.bar && s.footer === null, 'the fatal screen keeps the lights and the snow on the mark only', s)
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
