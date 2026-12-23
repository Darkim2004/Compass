import { existsSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { connect, check, finish, sleep } from './lib.mjs'

const FILE = join(process.env.APPDATA ?? '', 'Compass', 'ui-settings.json')
const SHOTS = process.argv[2] ?? null
const PAGE = 'settings:SettingsPagePCSystemDisplay'
const LAMP = `${PAGE}/Fixture_Lamp`

const p = await connect()

const rows = () =>
  p.eval(`[...document.querySelectorAll('[role=option]')].map((row) => {
    const symbol = row.querySelector('.setting-symbol')
    const box = symbol?.getBoundingClientRect()
    return {
      text: [...row.children].slice(1).map((part) => [...part.querySelectorAll(':scope > span')].map((span) => span.textContent)),
      label: row.lastElementChild.textContent,
      symbol: symbol?.textContent.codePointAt(0).toString(16) ?? null,
      font: symbol ? getComputedStyle(symbol).fontFamily : null,
      size: box ? [Math.round(box.width), Math.round(box.height)] : null,
    }
  })`)
const search = async (text) => {
  await p.set(text)
  return p.until((x) => !x.pending && x.rowsRevision === x.revision, `results for ${text}`)
}
const shot = async (name) => {
  if (SHOTS !== null) await p.shot(join(SHOTS, `${name}.png`))
}

p.show()
await sleep(300)

let s = await search('lamp')
check(s.rows[0] === PAGE && s.rows.at(-1) === LAMP, 'the page comes first and its setting last', s.rows)
let r = await rows()
const [page, lamp] = [r[0], r.at(-1)]
check(page.text[0].join() === 'Lamp settings' && page.label === 'Windows setting', 'a page shows its name and its type', page)
check(lamp.text[0].join() === 'Lamp colour,Lamp settings', 'a single setting shows the page it is on', lamp)
check(page.symbol === 'e770' && /Windows Settings Symbols/.test(page.font), "a symbol of Settings' own font uses it", page)
check(lamp.symbol === 'e793' && /Segoe Fluent Icons/.test(lamp.font), 'the others use the installed font', lamp)
check([page, lamp].every((row) => row.size.join() === '20,20'), 'a symbol takes the place of an icon', [page.size, lamp.size])
const loaded = await p.eval(
  `document.fonts.ready.then(() => [...document.fonts].map((font) => [font.family.replaceAll('"', ''), font.status]))`,
)
check(loaded.join() === 'Windows Settings Symbols,loaded', "Settings' own font is served and loaded", loaded)
await shot('lamp')

s = await search('dusk')
check(s.rows[0] === LAMP, 'a hidden search word finds its setting', s.rows)
s = await search('lamp :kind file ')
check(!s.rows.some((path) => path.startsWith('settings:')), ':kind file leaves the settings out', s.rows)
await p.key('Escape')
await p.until((x) => x.text === '' && x.chips.length === 0, 'cleared')

await search('dusk')
const press = (label) => p.eval(`document.querySelector('button[aria-label="${label}"]').click()`)
await press('Open folder')
s = await p.until((x) => x.actionError !== null, 'the refused Open folder')
check(/no folder to show/.test(JSON.stringify(s.actionError)) && s.visible, 'Open folder says why it cannot', s.actionError)
await search('dusk')
await press('Copy path')
s = await p.until((x) => /no path to copy/.test(JSON.stringify(x.actionError)), 'the refused Copy path')
check(s.visible, 'Copy path says why it cannot', s.actionError)

const backup = existsSync(FILE) ? readFileSync(FILE) : null
const saved = backup === null ? {} : JSON.parse(backup.toString('utf8'))
const shown = async (on) => {
  writeFileSync(FILE, JSON.stringify({ ...saved, windows_settings: on }, null, 2))
  return p.until((x) => !x.pending && x.rows.some((path) => path.startsWith('settings:')) === on, `the switch turned ${on ? 'on' : 'off'}`)
}
try {
  await search('lamp')
  await shown(true)
  s = await shown(false)
  check(s.query === 'lamp', 'switched off, the settings leave the search shown', s.rows)
  s = await shown(true)
  check(s.rows[0] === PAGE, 'switched on, they come back', s.rows)
} finally {
  if (backup === null) rmSync(FILE, { force: true })
  else writeFileSync(FILE, backup)
}
await p.set('')
p.close()
finish()
