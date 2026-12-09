import { writeFileSync } from 'node:fs'
import { spawn, spawnSync } from 'node:child_process'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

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
    show() {
      spawnSync(EXE, [], { stdio: 'ignore' })
    },
  }
  return api
}

export const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms))

const powershell = (name, args) => ['-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', fileURLToPath(new URL(name, import.meta.url)), ...args]

export function windowRect(pid) {
  const found = spawnSync('powershell', powershell('winrect.ps1', ['-ProcessId', String(pid)]), { encoding: 'utf8', windowsHide: true })
  if (found.status !== 0) throw new Error(found.stderr)
  return JSON.parse(found.stdout.trim())
}

export function captureRegion(rect, expandedHeight) {
  const region = {
    x: rect.frame.left - 32,
    y: rect.frame.top - 32,
    w: (rect.frame.right - rect.frame.left + 64) & ~1,
    h: (expandedHeight + (rect.client.top - rect.frame.top) + 96) & ~1,
  }
  const { screen } = rect
  if (region.x < screen.left || region.y < screen.top || region.x + region.w > screen.right || region.y + region.h > screen.bottom) {
    throw new Error(
      `the capture region ${JSON.stringify(region)} is not within the primary monitor ${JSON.stringify(screen)}: ` +
        'FFmpeg records output 0, so start with the cursor on the primary monitor and keep it there',
    )
  }
  return region
}

export const MATTE = [0, 200, 0]
export const isMatte = (r, g, b) => Math.abs(r - MATTE[0]) <= 12 && Math.abs(g - MATTE[1]) <= 12 && Math.abs(b - MATTE[2]) <= 12

export async function startBackdrop(region, rect, launcherPid) {
  const child = spawn(
    'powershell',
    powershell('backdrop.ps1', [
      '-X', String(region.x - 200), '-Y', String(region.y - 200), '-Width', String(region.w + 400), '-Height', String(region.h + 400),
      '-Launcher', String(rect.hwnd), '-LauncherPid', String(launcherPid),
      '-WindowLeft', String(rect.window.left), '-WindowTop', String(rect.window.top), '-WindowRight', String(rect.window.right),
      '-Parent', String(process.pid),
    ]),
    { stdio: ['ignore', 'pipe', 'pipe'], windowsHide: true },
  )
  const problems = []
  let stopped = false
  let errors = ''
  let pending = ''
  let settle
  const ready = new Promise((resolve, reject) => (settle = { resolve, reject }))
  child.stdout.setEncoding('utf8')
  child.stdout.on('data', (chunk) => {
    pending += chunk
    for (let end = pending.indexOf('\n'); end >= 0; end = pending.indexOf('\n')) {
      const line = pending.slice(0, end).trim()
      pending = pending.slice(end + 1)
      if (line === 'ready') settle.resolve()
      else if (line.startsWith('restacked ')) problems.push(`the backdrop had to be put back under the launcher, over ${line.slice(10)}`)
      else if (line.startsWith('error ')) problems.push(`backdrop: ${line.slice(6)}`)
    }
  })
  child.stderr.on('data', (chunk) => (errors += chunk))
  child.on('close', (code) => {
    if (!stopped) problems.push(`the backdrop closed early (exit ${code})${errors.trim() ? `: ${errors.trim()}` : ''}`)
    settle.reject(new Error(problems.join('; ')))
  })
  const stop = () => {
    if (stopped) return
    stopped = true
    spawnSync('taskkill', ['/PID', String(child.pid), '/T', '/F'], { stdio: 'ignore' })
  }
  process.on('exit', stop)
  const timeout = setTimeout(() => settle.reject(new Error(`the backdrop was not ready after 15 s${errors.trim() ? `: ${errors.trim()}` : ''}`)), 15000)
  try {
    await ready
  } catch (error) {
    stop()
    throw error
  } finally {
    clearTimeout(timeout)
  }
  return { stop, problems: () => [...problems] }
}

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
