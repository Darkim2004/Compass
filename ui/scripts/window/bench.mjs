// Keystroke-to-paint in the real window: typing traces replayed through the
// page's own change handler (`window.__compass.replay`); each sample ends
// when the reply is painted. `node bench.mjs`, after `start.ps1 -Pipe <the
// pipe of a host with a real index>` (docs/BENCHMARKS.md).
import { connect, sleep } from './lib.mjs'

const p = await connect()
p.show()
await sleep(500)

const prefixes = (word) => [...word].map((_, i) => word.slice(0, i + 1))
const traces = {
  discord: prefixes('discord'),
  'dsicord (typo)': prefixes('dsicord'),
  powershell: prefixes('powershell'),
  settings: prefixes('settings'),
  'report q3': prefixes('report q3'),
  'index.ts': prefixes('index.ts'),
  'backspaces': ['discord', 'discor', 'disco', 'disc', 'dis', 'di', 'd'],
  '*.pdf (wildcard)': prefixes('*.pdf'),
}
const REPEATS = 5
const samples = []
for (let round = 0; round < REPEATS; round++) {
  for (const [name, texts] of Object.entries(traces)) {
    await p.eval(`window.__compass.replay([''])`)
    const result = await p.eval(`window.__compass.replay(${JSON.stringify(texts)})`)
    // The first round warms the file cache and the icon cache.
    if (round > 0) for (const sample of result) samples.push({ trace: name, ...sample })
  }
}
const quantile = (values, q) => {
  const sorted = [...values].sort((a, b) => a - b)
  return sorted[Math.min(sorted.length - 1, Math.ceil(q * sorted.length) - 1)]
}
const line = (label, values) =>
  `${label.padEnd(26)} n=${String(values.length).padStart(3)}  p50 ${quantile(values, 0.5).toFixed(1).padStart(6)}  p95 ${quantile(values, 0.95).toFixed(1).padStart(6)}  p99 ${quantile(values, 0.99).toFixed(1).padStart(6)}  max ${Math.max(...values).toFixed(1).padStart(6)} ms`
console.log(line('all keystrokes', samples.map((s) => s.ms)))
for (const [label, test] of [
  ['1-2 characters', (s) => s.text.length <= 2],
  ['3-5 characters', (s) => s.text.length >= 3 && s.text.length <= 5],
  ['6+ characters', (s) => s.text.length >= 6],
]) {
  const values = samples.filter(test).map((s) => s.ms)
  if (values.length) console.log(line(label, values))
}
for (const name of Object.keys(traces)) console.log(line(name, samples.filter((s) => s.trace === name).map((s) => s.ms)))
const statuses = {}
for (const s of samples) statuses[s.status] = (statuses[s.status] ?? 0) + 1
console.log('statuses', JSON.stringify(statuses))

// Typing faster than the replies: 7 keystrokes 15 ms apart, latest wins.
const bursts = []
for (let round = 0; round < 6; round++) {
  await p.eval(`window.__compass.replay([''])`)
  const ms = await p.eval(`(async () => {
    const input = document.getElementById('compass-input')
    const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set
    const start = performance.now()
    for (const text of ${JSON.stringify(prefixes('discor'))}) {
      set.call(input, text)
      input.dispatchEvent(new Event('input', { bubbles: true }))
      await new Promise((resolve) => setTimeout(resolve, 15))
    }
    const last = performance.now()
    const [sample] = await window.__compass.replay(['discord'])
    return { total: performance.now() - start, last: sample.ms, typing: last - start, status: sample.status, rows: sample.rows }
  })()`)
  if (round > 0) bursts.push(ms)
}
console.log('burst of 7 keystrokes 15 ms apart: last keystroke to paint', bursts.map((b) => b.last.toFixed(1)).join(', '), 'ms; first keystroke to final paint', bursts.map((b) => b.total.toFixed(0)).join(', '), 'ms')
const info = await p.eval(`JSON.stringify({ dpr: devicePixelRatio, rows: document.querySelectorAll('[role=option]').length, warning: window.__compass.state().footerWarning })`)
console.log(info)
await p.eval(`window.__compass.replay([''])`)
p.close()
