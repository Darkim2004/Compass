// Helpers to drive the launcher's page through WebView2's DevTools port.
// In-page only: no OS-level input (AGENTS.md: never inject keystrokes).
// `start.ps1` starts the host and the launcher these scripts talk to.
import { writeFileSync } from 'node:fs'
import { spawnSync } from 'node:child_process'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

/** The repository root, and the test folder `start.ps1` fills. */
export const ROOT = fileURLToPath(new URL('../../../', import.meta.url))
export const TEST = join(ROOT, '.tools', 'ui-test')
export const FIXTURE = join(TEST, 'fixture')
export const EXE = join(TEST, 'bin', 'compass-ui.exe')
export const PORT = Number(process.env.COMPASS_UI_DEVTOOLS_PORT ?? 9333)

export async function connect(port = PORT) {
  const targets = await (await fetch(`http://127.0.0.1:${port}/json`)).json()
  const page = targets.find((target) => target.type === 'page')
  if (!page) throw new Error('no page target')
  const socket = new WebSocket(page.webSocketDebuggerUrl)
  await new Promise((resolve, reject) => {
    socket.onopen = resolve
    socket.onerror = reject
  })
  let next = 0
  const waiting = new Map()
  socket.onmessage = (event) => {
    const message = JSON.parse(event.data)
    const done = waiting.get(message.id)
    if (done) {
      waiting.delete(message.id)
      done(message)
    }
  }
  const send = (method, params = {}) =>
    new Promise((resolve, reject) => {
      const id = ++next
      waiting.set(id, (message) => (message.error ? reject(new Error(JSON.stringify(message.error))) : resolve(message.result)))
      socket.send(JSON.stringify({ id, method, params }))
    })
  const KEYS = { Enter: 13, Escape: 27, ArrowDown: 40, ArrowUp: 38, ArrowLeft: 37, ArrowRight: 39, Delete: 46, PageDown: 34, PageUp: 33, Tab: 9, Backspace: 8, c: 67 }
  const api = {
    send,
    close: () => socket.close(),
    async eval(expression) {
      const result = await send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true })
      if (result.exceptionDetails) throw new Error(JSON.stringify(result.exceptionDetails.exception ?? result.exceptionDetails))
      return result.result.value
    },
    state: () => api.eval('window.__compass.state()'),
    async key(key, { ctrl = false, shift = false } = {}) {
      const base = {
        key,
        code: key.length === 1 ? 'Key' + key.toUpperCase() : key,
        windowsVirtualKeyCode: KEYS[key] ?? 0,
        modifiers: (ctrl ? 2 : 0) | (shift ? 8 : 0),
      }
      await send('Input.dispatchKeyEvent', { type: 'rawKeyDown', ...base })
      await send('Input.dispatchKeyEvent', { type: 'keyUp', ...base })
    },
    type: (text) => send('Input.insertText', { text }),
    /** Set the whole input text through the page's own change path and wait for the painted reply. */
    set: (text) => api.eval(`window.__compass.replay([${JSON.stringify(text)}]).then(() => window.__compass.state())`),
    async mouse(type, x, y, extra = {}) {
      await send('Input.dispatchMouseEvent', { type, x, y, button: 'none', ...extra })
    },
    async shot(file) {
      const { data } = await send('Page.captureScreenshot', { format: 'png' })
      writeFileSync(file, Buffer.from(data, 'base64'))
    },
    async until(predicate, what, timeout = 6000) {
      const start = Date.now()
      for (;;) {
        const state = await api.state()
        if (predicate(state)) return state
        if (Date.now() - start > timeout) throw new Error(`timed out waiting for ${what}: ${JSON.stringify(state).slice(0, 600)}`)
        await sleep(50)
      }
    },
    /** A second launch only shows the resident window. */
    show() {
      spawnSync(EXE, [], { stdio: 'ignore' })
    },
  }
  return api
}

export const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms))

/**
 * `get()` once `test` holds of it, or its last value after `timeout` ms. The
 * window takes 150 ms to change height (resize.rs), and the page sees its new
 * height only at the end: read a height through this.
 */
export async function settled(get, test, timeout = 1000) {
  const start = Date.now()
  for (;;) {
    const value = await get()
    if (test(value) || Date.now() - start > timeout) return value
    await sleep(25)
  }
}

let failures = 0
export function check(condition, what, detail = '') {
  if (condition) console.log('ok  ', what)
  else {
    failures += 1
    console.log('FAIL', what, detail === '' ? '' : JSON.stringify(detail).slice(0, 500))
  }
}
export function finish() {
  console.log(failures === 0 ? 'ALL PASSED' : `${failures} FAILED`)
  process.exitCode = failures === 0 ? 0 : 1
}
