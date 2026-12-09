import { writeFileSync } from 'node:fs'
import { spawn, spawnSync } from 'node:child_process'
import { join } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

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

export function captureRegion(rect, expandedHeight, scale) {
  if (scale !== 1) {
    throw new Error(`the launcher is at ${Math.round(scale * 100)} % scaling: these checks read the screen at 100 % only (winrect.ps1 and backdrop.ps1 run DPI-unaware)`)
  }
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

export function startBackdrop(region, rect, launcherPid) {
  const child = spawn(
    'powershell',
    powershell('backdrop.ps1', [
      '-X', String(region.x - 200), '-Y', String(region.y - 200), '-Width', String(region.w + 400), '-Height', String(region.h + 400),
      '-Launcher', String(rect.hwnd), '-LauncherPid', String(launcherPid),
      '-WindowLeft', String(rect.window.left), '-WindowTop', String(rect.window.top), '-WindowRight', String(rect.window.right),
      '-Parent', String(process.pid),
    ]),
    { stdio: ['pipe', 'pipe', 'pipe'], windowsHide: true },
  )
  return watchBackdrop(child)
}

const settledWithin = async (promise, ms) => {
  let timer
  try {
    return await Promise.race([promise, new Promise((resolve) => (timer = setTimeout(resolve, ms, 'late')))])
  } finally {
    clearTimeout(timer)
  }
}

export async function watchBackdrop(child, { readyWithin = 15000, stopWithin = 3000, closeWithin = 2000 } = {}) {
  const problems = []
  let isReady = false
  let stopAsked = false
  let errors = ''
  let pending = ''
  let settle
  const ready = new Promise((resolve, reject) => (settle = { resolve, reject }))
  const stderr = () => (errors.trim() ? `: ${errors.trim()}` : '')
  const kill = () => child.kill()
  child.stdin?.on('error', () => {}) // the helper may be gone before it is asked to stop
  child.stdout.setEncoding('utf8')
  child.stdout.on('data', (chunk) => {
    pending += chunk
    for (let at = pending.indexOf('\n'); at >= 0; at = pending.indexOf('\n')) {
      const line = pending.slice(0, at).trim()
      pending = pending.slice(at + 1)
      if (line === 'ready') {
        isReady = true
        settle.resolve()
      } else if (line.startsWith('restacked ')) problems.push(`the backdrop had to be put back under the launcher, over ${line.slice(10)}`)
      else if (line.startsWith('error ')) problems.push(`backdrop: ${line.slice(6)}`)
    }
  })
  child.stderr.on('data', (chunk) => (errors += chunk))
  child.on('error', (error) => {
    problems.push(`the backdrop could not ${isReady ? 'be stopped' : 'run'}: ${error.message}`)
    settle.reject(new Error(problems.join('; ')))
  })
  process.on('exit', kill)
  const closed = new Promise((resolve) =>
    child.on('close', (code, signal) => {
      if (!stopAsked || code !== 0) problems.push(`the backdrop ${stopAsked ? 'ended' : 'closed early'} with exit ${code ?? signal}${stderr()}`)
      settle.reject(new Error(problems.join('; ')))
      process.off('exit', kill)
      resolve('closed')
    }),
  )
  const timeout = setTimeout(() => settle.reject(new Error(`the backdrop was not ready after ${readyWithin / 1000} s${stderr()}`)), readyWithin)
  try {
    await ready
  } catch (error) {
    kill()
    throw error
  } finally {
    clearTimeout(timeout)
  }
  return {
    async finish() {
      stopAsked = true
      child.stdin.end()
      let outcome = await settledWithin(closed, stopWithin)
      if (outcome === 'late') {
        problems.push(`the backdrop did not stop within ${stopWithin / 1000} s of being asked`)
        kill()
        outcome = await settledWithin(closed, closeWithin)
      }
      if (outcome === 'late') {
        problems.push(`the backdrop (process ${child.pid}) could not be closed; it closes itself when this script ends`)
        for (const stream of [child.stdin, child.stdout, child.stderr]) stream.destroy()
        child.unref()
      }
      return [...problems]
    },
  }
}

async function selfTest() {
  const fake = (script) => spawn(process.execPath, ['-e', script], { stdio: ['pipe', 'pipe', 'pipe'] })
  const obeys = `process.stdin.on('end', () => process.exit(0)); process.stdin.resume(); console.log('ready');`
  const deaf = `console.log('ready'); setInterval(() => {}, 1000)`
  const unkillable = () => {
    const child = fake(deaf)
    child.forceKill = child.kill.bind(child)
    child.kill = () => {
      child.emit('error', Object.assign(new Error('kill EPERM'), { code: 'EPERM' }))
      return false
    }
    return child
  }
  const gone = (pid) => {
    try {
      process.kill(pid, 0)
      return false
    } catch {
      return true
    }
  }
  const outcome = async (child, wait) => {
    try {
      const backdrop = await watchBackdrop(child, { readyWithin: 5000, stopWithin: 500, closeWithin: 500 })
      if (wait === 'gone') {
        const until = Date.now() + 5000
        while (!gone(child.pid) && Date.now() < until);
      } else await sleep(wait)
      return { ready: true, problems: await backdrop.finish() }
    } catch (error) {
      return { ready: false, problems: [error.message] }
    } finally {
      child.forceKill?.()
    }
  }
  const has = (problems, text) => problems.some((problem) => problem.includes(text))
  const cases = [
    ['a quiet run', () => fake(obeys), 200, (r) => r.ready && r.problems.length === 0],
    ['a repair written as the capture ends', () => fake(`${obeys} console.log('restacked Intruder (process 1)')`), 0, (r) => r.ready && r.problems.length === 1 && has(r.problems, 'put back')],
    ['an error, then the exit it causes', () => fake(`${obeys} setTimeout(() => { console.log('error launcher gone'); process.exit(1) }, 50)`), 400, (r) => r.ready && has(r.problems, 'launcher gone') && has(r.problems, 'closed early with exit 1')],
    ['an exit with nothing said', () => fake(`${obeys} setTimeout(() => process.exit(3), 50)`), 400, (r) => r.ready && r.problems.length === 1 && has(r.problems, 'closed early with exit 3')],
    ['an exit Node has not yet reported when the capture ends', () => fake(`${obeys} setTimeout(() => process.exit(3), 100)`), 'gone', (r) => r.ready && r.problems.length === 1 && has(r.problems, 'exit 3')],
    ['a helper that does not stop when asked', () => fake(deaf), 0, (r) => r.ready && has(r.problems, 'did not stop') && !has(r.problems, 'could not be closed')],
    ['a helper that cannot be stopped', unkillable, 0, (r) => r.ready && has(r.problems, 'could not be stopped') && has(r.problems, 'could not be closed')],
    ['an exit before ready', () => fake(`console.error('no launcher'); process.exit(1)`), 0, (r) => !r.ready && has(r.problems, 'no launcher')],
    ['a program that cannot start', () => spawn('compass-no-such-program', [], { stdio: ['pipe', 'pipe', 'pipe'] }), 0, (r) => !r.ready && has(r.problems, 'could not run')],
  ]
  let failures = 0
  for (const [name, start, wait, expected] of cases) {
    const result = await outcome(start(), wait)
    const ok = expected(result)
    if (!ok) failures++
    console.log(`${ok ? 'ok  ' : 'FAIL'} ${name}: ${result.ready ? 'ready' : 'not ready'}${result.problems.length ? ` (${result.problems.join('; ')})` : ''}`)
  }
  process.exitCode = failures === 0 ? 0 : 1
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) await selfTest()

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
