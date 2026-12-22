import { join } from 'node:path'
import { connect, check, finish, settled, sleep, startHost, stopHost, until } from './lib.mjs'

const SHOTS = process.argv[2] ?? null
const EXPANDED = 432

const p = await connect()
const read = (ms) =>
  p.eval(
    `(() => {
      const text = (selector) => document.querySelector(selector)?.textContent ?? null
      const tabs = [...document.querySelectorAll('[role=tab]')]
      const bar = document.querySelector('.index-bar')?.getBoundingClientRect()
      const parts = [...document.querySelectorAll('.index-segment')].map((part) => part.getBoundingClientRect())
      return {
        h: innerHeight,
        title: text('h1'),
        focus: document.activeElement?.id ?? null,
        headline: text('h2'),
        count: Number(text('.index-count')?.replaceAll(',', '') ?? NaN),
        tabs: tabs.map((tab) => tab.innerText.split('\\n')),
        facts: Object.fromEntries([...document.querySelectorAll('.index-facts dt')].map((name) => [name.textContent, name.nextElementSibling.textContent])),
        filled: bar === undefined ? null : Math.abs(parts.at(-1).right - bar.right) < 1 && parts[0].left === bar.left,
        service: [...document.querySelectorAll('span')].map((one) => one.textContent).find((one) => /^Search service: /.test(one)) ?? null,
        buttons: [...document.querySelectorAll('button')].map((button) => button.textContent.trim()),
        wide: [...document.querySelectorAll('main, main *')].some((one) => one.scrollWidth > one.clientWidth + 1 && getComputedStyle(one).overflowX === 'auto'),
      }
    })()`,
    ms,
  )
const wait = (test, what, timeout = 4000) => until(read, test, what, timeout)
const click = (selector) => p.eval(`document.querySelector(${JSON.stringify(selector)}).click()`)
const shot = async (name) => {
  if (SHOTS === null) return
  await sleep(700)
  await p.shot(join(SHOTS, `${name}.png`))
}
const reenter = async () => {
  await p.key('Escape')
  const main = await wait((x) => x.title === 'Settings', 'the main settings page')
  await click('#settings-index')
  return main
}

p.show()
await sleep(300)
await p.set('note')
await p.until((x) => !x.pending && x.rowsRevision === x.revision && x.rows.length > 0, 'results for note')
await click('button[aria-label=Settings]')
await wait((x) => x.title === 'Settings', 'the main settings page')
await click('#settings-index')

let s = await wait((x) => x.headline === 'Everything is indexed', 'the fixture to be indexed', 10000)
check(s.title === 'Index status' && s.focus === 'index-headline', 'the page opens with the headline focused', s)
check((await settled(read, (x) => x.h === EXPANDED)).h === EXPANDED, `it keeps the expanded height (${EXPANDED} px)`, s.h)
const [drive, amount] = s.tabs[0]
check(s.tabs.length === 1 && /[A-Z]:/.test(drive), `it lists the drive of the fixture (${drive})`, s.tabs)
check(s.count > 60 && Number(amount.replaceAll(',', '')) === s.count, `whose count is the total (${s.count})`, s)
check(s.filled === true && !s.wide, 'the bar is filled from edge to edge, and nothing scrolls sideways', s)
check(
  s.facts.Names === 'Complete' && s.facts.Changes === 'Followed live, rescanned every 15 min' && /^Today, /.test(s.facts['Last scanned']),
  'the facts of a watched drive',
  s.facts,
)
s = await wait((x) => x.facts['File system'] !== undefined, "the drive's file system")
check(/^[\w-]+$/.test(s.facts['File system']), `with its file system (${s.facts['File system']})`, s.facts)
check(s.service === 'Search service: Running' && !s.buttons.includes('Pause refresh'), 'the service runs, and a settled index is not asked again', s)
await shot('index-status')

s = await reenter()
check(s.focus === 'settings-index', 'Esc goes back to its category', s.focus)
await wait((x) => x.headline === 'Everything is indexed', 'the page again')

stopHost()
await reenter()
s = await wait((x) => x.headline === 'Search unavailable', 'the stopped service to be told', 8000)
check(
  s.service === 'Search service: Not reachable' && s.tabs.length === 0 && s.buttons.includes('Pause refresh'),
  'a stopped service is told, and asked again',
  s,
)
await shot('index-status-down')
startHost()
const started = Date.now()
s = await wait((x) => x.headline === 'Everything is indexed', 'the page to recover', 15000)
check(s.tabs.length === 1, `the page is back ${Date.now() - started} ms after the service, on its own`, s)
await sleep(100)
await p.key('Escape')
await p.key('Escape')
p.close()
finish()
setTimeout(() => process.exit(), 200)
