import { openSync, readFileSync, writeFileSync } from 'node:fs'
import { spawn, spawnSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { createServer } from 'node:http'
import net from 'node:net'
import { join } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

export const ROOT = fileURLToPath(new URL('../../../', import.meta.url))
export const TEST = join(ROOT, '.tools', 'ui-test')
export const FIXTURE = join(TEST, 'fixture')
export const EXE = join(TEST, 'bin', 'compass-ui.exe')
export const PIPE = '\\\\.\\pipe\\Compass.UiTest'
export const PORT = Number(process.env.COMPASS_UI_DEVTOOLS_PORT ?? 9333)

export const CONNECT_WITHIN = 10000
export const REQUEST_WITHIN = 30000
export const SHOW_WITHIN = 10000
export const HELPER_WITHIN = 20000

const HOST_ID = join(TEST, 'host.pid')

export function stopHost() {
  try {
    process.kill(Number(readFileSync(HOST_ID, 'utf8').trim()))
  } catch {
  }
}

export function startHost() {
  const host = spawn(join(ROOT, 'target', 'release', 'compass-service.exe'), ['--foreground'], {
    env: { ...process.env, COMPASS_DATA_DIR: join(TEST, 'data'), COMPASS_ROOTS: FIXTURE, COMPASS_PIPE_NAME: PIPE },
    detached: true,
    stdio: ['ignore', openSync(join(TEST, 'host-out.log'), 'a'), openSync(join(TEST, 'host-err.log'), 'a')],
  })
  host.unref()
  writeFileSync(HOST_ID, String(host.pid))
}

const seconds = (ms) => `${Number((ms / 1000).toFixed(1))} s`
const remaining = (deadline) => deadline - performance.now()

export async function within(promise, ms, what) {
  let timer
  try {
    return await Promise.race([promise, new Promise((resolve, reject) => (timer = setTimeout(() => reject(new Error(`${what}: no answer within ${seconds(ms)}`)), ms)))])
  } finally {
    clearTimeout(timer)
  }
}

const describe = (method, params) =>
  method === 'Runtime.evaluate' ? `${method} ${params.expression.replace(/\s+/g, ' ').slice(0, 80)}` : method

export async function connect(port = PORT, timeout = CONNECT_WITHIN) {
  const deadline = performance.now() + timeout
  const where = `DevTools on port ${port}`
  let targets
  try {
    const signal = AbortSignal.timeout(Math.max(1, Math.ceil(remaining(deadline))))
    targets = await (await fetch(`http://127.0.0.1:${port}/json`, { signal })).json()
  } catch (error) {
    const reason = error.name === 'TimeoutError' ? `no answer within ${seconds(timeout)}` : (error.cause?.code ?? error.message)
    throw new Error(`${where} did not answer (${reason}): is the launcher of start.ps1 running?`)
  }
  const late = (what) => new Error(`${where}: ${what}: no answer within ${seconds(timeout)}`)
  if (remaining(deadline) <= 0) throw late('the page list')
  const page = Array.isArray(targets) ? targets.find((target) => target.type === 'page') : undefined
  if (!page) throw new Error(`${where} lists no page`)
  const socket = new WebSocket(page.webSocketDebuggerUrl)
  try {
    await within(
      new Promise((resolve, reject) => {
        socket.onopen = resolve
        socket.onerror = () => reject(new Error(`${where}: the page's socket did not open`))
      }),
      Math.max(0, remaining(deadline)),
      `${where}: the page's socket`,
    )
    if (remaining(deadline) <= 0) throw late("the page's socket")
  } catch (error) {
    socket.close()
    throw remaining(deadline) <= 0 ? late("the page's socket") : error
  }
  let next = 0
  let lost = null
  const waiting = new Map()
  const loseAll = (reason) => {
    lost ??= reason
    for (const entry of waiting.values()) entry.fail(lost)
    waiting.clear()
  }
  socket.onerror = () => loseAll('the DevTools connection was lost (did the launcher exit?)')
  socket.onclose = () => loseAll('the DevTools connection was lost (did the launcher exit?)')
  socket.onmessage = (event) => {
    const message = JSON.parse(event.data)
    const entry = waiting.get(message.id)
    if (entry) {
      waiting.delete(message.id)
      entry.answer(message)
    }
  }
  const send = (method, params = {}, ms = REQUEST_WITHIN) =>
    new Promise((resolve, reject) => {
      const what = describe(method, params)
      if (lost !== null) {
        reject(new Error(`${what}: ${lost}`))
        return
      }
      const id = ++next
      const deadline = performance.now() + ms
      const late = () => reject(Object.assign(new Error(`${what}: no answer within ${seconds(ms)}`), { timedOut: true }))
      const timer = setTimeout(() => {
        waiting.delete(id)
        late()
      }, ms)
      waiting.set(id, {
        answer(message) {
          clearTimeout(timer)
          // A busy script can be handed the reply before the overdue timer runs.
          if (remaining(deadline) <= 0) late()
          else if (message.error) reject(new Error(`${what}: ${JSON.stringify(message.error)}`))
          else resolve(message.result)
        },
        fail(reason) {
          clearTimeout(timer)
          reject(new Error(`${what}: ${reason}`))
        },
      })
      socket.send(JSON.stringify({ id, method, params }))
    })
  const KEYS = { Enter: 13, Escape: 27, ArrowDown: 40, ArrowUp: 38, ArrowLeft: 37, ArrowRight: 39, Delete: 46, PageDown: 34, PageUp: 33, Tab: 9, Backspace: 8, c: 67 }
  const api = {
    send,
    close: () => socket.close(),
    async eval(expression, ms = REQUEST_WITHIN) {
      const result = await send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true }, ms)
      if (result.exceptionDetails) throw new Error(JSON.stringify(result.exceptionDetails.exception ?? result.exceptionDetails))
      return result.result.value
    },
    state: (ms = REQUEST_WITHIN) => api.eval('window.__compass.state()', ms),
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
    until: (predicate, what, timeout = 6000) => until(api.state, predicate, what, timeout),
    show: () => showWindow(),
  }
  return api
}

// A timer may fire up to a millisecond before the deadline it was set for.
const TIMER_SLACK = 2

async function* readings(get, deadline) {
  let read = false
  for (let left = remaining(deadline); left > 0; left = remaining(deadline)) {
    let value
    try {
      value = await get(Math.min(REQUEST_WITHIN, left))
    } catch (error) {
      if (read && error.timedOut && remaining(deadline) <= TIMER_SLACK) return
      throw error
    }
    if (remaining(deadline) <= 0) return
    read = true
    yield value
  }
}

export async function until(get, predicate, what, timeout = 6000) {
  const deadline = performance.now() + timeout
  let last = null
  try {
    for await (const value of readings(get, deadline)) {
      last = value
      if (predicate(value)) return value
      await sleep(Math.min(50, Math.max(0, remaining(deadline))))
    }
  } catch (error) {
    throw new Error(`while waiting for ${what}: ${error.message}`)
  }
  throw new Error(`timed out waiting for ${what} after ${seconds(timeout)}: ${JSON.stringify(last)?.slice(0, 600)}`)
}

export function run(file, args, what, { timeout = HELPER_WITHIN, ...options } = {}) {
  const result = spawnSync(file, args, { encoding: 'utf8', windowsHide: true, ...options, timeout })
  if (result.error?.code === 'ETIMEDOUT') throw Object.assign(new Error(`${what} did not finish within ${seconds(timeout)}`), { timedOut: true })
  if (result.error) throw new Error(`${what} could not run: ${result.error.message}`)
  if (result.status !== 0) {
    const errors = typeof result.stderr === 'string' && result.stderr.trim() ? `: ${result.stderr.trim()}` : ''
    throw new Error(`${what} failed (exit ${result.status ?? result.signal})${errors}`)
  }
  return result.stdout
}

export function showWindow(file = EXE, args = [], timeout = SHOW_WITHIN) {
  try {
    run(file, args, 'the launcher copy started to show the window', { timeout, stdio: 'ignore' })
  } catch (error) {
    if (!error.timedOut) throw error
    throw new Error(`no launcher was running to show the window: the copy started to show it did not exit within ${seconds(timeout)} and was stopped`)
  }
}

export const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms))

const powershell = (name, args) => ['-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', fileURLToPath(new URL(name, import.meta.url)), ...args]

export const runPowerShell = (command, what) => run('powershell', ['-NoProfile', '-Command', command], what).trim()

export const runHelper = (name, args = []) => run('powershell', powershell(name, args), name).trim()

export function windowRect(pid) {
  return JSON.parse(runHelper('winrect.ps1', ['-ProcessId', String(pid)]))
}

const PER_MONITOR_AWARE = 2

const evenSpan = (from, to, limit, needed) =>
  (to - from) % 2 === 0 ? [from, to] : to < limit ? [from, to + 1] : from < needed ? [from + 1, to] : [from, to - 1]

export function captureRegion(rect, { scale, pageWidth, expandedHeight, need, what }) {
  const { screen, frame, client } = rect
  if (rect.awareness !== PER_MONITOR_AWARE) {
    throw new Error(`the launcher's window is not per-monitor DPI aware (awareness ${rect.awareness}): its size on the screen is not the size its page reports`)
  }
  if (rect.dpi !== Math.round(scale * 96)) {
    throw new Error(`the page's scale ${scale} does not match its window's ${rect.dpi} DPI: was the launcher moved to another monitor during the run?`)
  }
  const expectedWidth = Math.round(pageWidth * scale)
  if (Math.abs(client.width - expectedWidth) > 1) {
    throw new Error(`the launcher's client area is ${client.width} px wide, but its page's ${pageWidth} px at scale ${scale} make ${expectedWidth}`)
  }
  // The launcher is centred on its monitor, and may be wider than it: what the analysis reads is checked below.
  const centre = client.left + client.width / 2
  if (centre < screen.left || centre >= screen.right || client.top < screen.top || client.top >= screen.bottom) {
    throw new Error(
      `the launcher ${JSON.stringify(frame)} is not on the primary monitor ${JSON.stringify(screen)}: ` +
        'FFmpeg records output 0, so start with the cursor on the primary monitor and keep it there',
    )
  }
  const margin = Math.round(32 * scale)
  const [left, right] = evenSpan(
    Math.max(screen.left, frame.left - margin),
    Math.min(screen.right, Math.max(frame.right + margin, need.x + need.width)),
    screen.right,
    need.x,
  )
  const [top, bottom] = evenSpan(
    Math.max(screen.top, frame.top - margin),
    Math.min(screen.bottom, Math.max(client.top + expandedHeight + 2 * margin, need.y + need.height)),
    screen.bottom,
    need.y,
  )
  const region = { x: left, y: top, w: right - left, h: bottom - top }
  const short = [
    ['left of', region.x - need.x],
    ['above', region.y - need.y],
    ['right of', need.x + need.width - (region.x + region.w)],
    ['below', need.y + need.height - (region.y + region.h)],
  ].filter(([, missing]) => missing > 0)
  if (short.length > 0) {
    const [side, missing] = short[0]
    throw new Error(
      `${what} needs ${missing} px more ${side} the launcher than the primary monitor ${JSON.stringify(screen)} leaves at ${Math.round(scale * 100)} % ` +
        `(it reads ${JSON.stringify(need)}): lower the scaling or use a larger primary monitor`,
    )
  }
  return region
}

export const MATTE = [0, 200, 0]
export const isMatte = (r, g, b) => Math.abs(r - MATTE[0]) <= 12 && Math.abs(g - MATTE[1]) <= 12 && Math.abs(b - MATTE[2]) <= 12

export async function warmUpBackdrop(page) {
  // Acrylic can keep the old desktop sample even through a resize over the matte.
  await page.eval("window.__TAURI_INTERNALS__.invoke('hide')")
  await sleep(400)
  page.show()
  await sleep(800)
}

export function tintProblem(frames, colourAt) {
  let first
  for (const frame of frames) {
    const colour = colourAt(frame)
    const [r, g, b] = colour
    if (isMatte(r, g, b) || Math.min(r, b) < 9 || g - Math.max(r, b) < 32) {
      return `no green Acrylic tint on the bar at frame ${frame} (RGB ${colour})`
    }
    first ??= colour
    if (colour.some((v, i) => Math.abs(v - first[i]) > 14)) return `the bar's tint changed from RGB ${first} to ${colour} at frame ${frame}`
  }
  return null
}

export function startBackdrop(region, rect, launcherPid) {
  const child = spawn(
    'powershell',
    powershell('backdrop.ps1', [
      '-X', String(region.x), '-Y', String(region.y), '-Width', String(region.w), '-Height', String(region.h), '-Margin', '200',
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

async function backdropSelfTest() {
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
  return failures
}

export async function settled(get, test, timeout = 2000) {
  const deadline = performance.now() + timeout
  let last
  let read = false
  for await (const value of readings(get, deadline)) {
    last = value
    read = true
    if (test(value)) return value
    await sleep(25)
  }
  if (!read) throw new Error(`nothing was read within ${seconds(timeout)}`)
  return last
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

function readFrame(buffer) {
  if (buffer.length < 2) return null
  let length = buffer[1] & 0x7f
  let at = 2
  if (length === 126) {
    if (buffer.length < 4) return null
    length = buffer.readUInt16BE(2)
    at = 4
  } else if (length === 127) {
    if (buffer.length < 10) return null
    length = Number(buffer.readBigUInt64BE(2))
    at = 10
  }
  const masked = (buffer[1] & 0x80) !== 0
  const mask = masked ? buffer.subarray(at, at + 4) : null
  if (masked) at += 4
  if (buffer.length < at + length) return null
  const payload = Buffer.from(buffer.subarray(at, at + length))
  if (mask) for (let i = 0; i < payload.length; i++) payload[i] ^= mask[i % 4]
  return { opcode: buffer[0] & 0x0f, text: payload.toString('utf8'), size: at + length }
}

function textFrame(text) {
  const body = Buffer.from(text)
  const head = body.length < 126 ? Buffer.from([0x81, body.length]) : Buffer.from([0x81, 126, body.length >> 8, body.length & 0xff])
  return Buffer.concat([head, body])
}

const listening = (server) => new Promise((resolve) => server.listen(0, '127.0.0.1', () => resolve(server.address().port)))

async function fakeDevTools({ json = 'answer', page = 'answer', replyAfter = 0 } = {}) {
  const connections = new Set()
  const server = createServer((request, response) => {
    if (json === 'stall') return
    response.setHeader('content-type', 'application/json')
    response.end(JSON.stringify([{ type: 'page', webSocketDebuggerUrl: `ws://127.0.0.1:${server.address().port}/page` }]))
  })
  server.on('connection', (connection) => {
    connections.add(connection)
    connection.on('close', () => connections.delete(connection))
  })
  server.on('upgrade', (request, connection) => {
    connection.on('error', () => {})
    if (page === 'stall') return
    const accept = createHash('sha1').update(request.headers['sec-websocket-key'] + '258EAFA5-E914-47DA-95CA-C5AB0DC85B11').digest('base64')
    connection.write(`HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`)
    let pending = Buffer.alloc(0)
    connection.on('data', (chunk) => {
      pending = Buffer.concat([pending, chunk])
      for (let frame = readFrame(pending); frame; frame = readFrame(pending)) {
        pending = pending.subarray(frame.size)
        if (frame.opcode !== 1 || page === 'silent') continue
        if (page === 'close') {
          connection.destroy()
          return
        }
        const { id, params } = JSON.parse(frame.text)
        const reply = textFrame(JSON.stringify({ id, result: { result: { value: params?.expression ?? null } } }))
        setTimeout(() => connection.writable && connection.write(reply), replyAfter)
      }
    })
  })
  const port = await listening(server)
  return {
    port,
    close() {
      for (const connection of connections) connection.destroy()
      server.close()
    },
  }
}

async function connectionSelfTest() {
  const timed = async (work) => {
    const start = performance.now()
    try {
      return { value: await work(), ms: Math.round(performance.now() - start) }
    } catch (error) {
      return { error: error.message, ms: Math.round(performance.now() - start) }
    }
  }
  const closedPort = await new Promise((resolve) => {
    const server = net.createServer()
    listening(server).then((port) => server.close(() => resolve(port)))
  })
  const block = (ms) => {
    const end = performance.now() + ms
    while (performance.now() < end);
  }
  const slowAfter = (quick) => {
    let calls = 0
    return async () => {
      if (++calls > quick) block(100)
      return calls
    }
  }
  const lastPoll = (failure) => (ms) =>
    ms > 100 ? Promise.resolve('read') : new Promise((resolve, reject) => setTimeout(() => reject(failure()), ms))
  const withSocket = async ({ busyFor = 0 }, work) => {
    const Real = globalThis.WebSocket
    const sockets = []
    globalThis.WebSocket = class {
      constructor() {
        sockets.push(this)
        block(busyFor)
        queueMicrotask(() => this.onopen())
      }
      send(text) {
        this.sent = JSON.parse(text)
      }
      close() {
        this.closed = true
      }
    }
    try {
      return await work(sockets)
    } finally {
      globalThis.WebSocket = Real
    }
  }
  const node = process.execPath
  const forever = ['-e', 'setInterval(() => {}, 1000)']
  const withFake = (options, work) => async () => {
    const fake = await fakeDevTools(options)
    try {
      return await work(fake.port)
    } finally {
      fake.close()
    }
  }
  const cases = [
    ['a port nobody listens on', async () => {
      const r = await timed(() => connect(closedPort, 2000))
      return [r.error?.includes('ECONNREFUSED') && r.ms < 1500, r]
    }],
    ['a port that accepts and never answers', async () => {
      const silent = net.createServer((connection) => connection.on('error', () => {}))
      const port = await listening(silent)
      const r = await timed(() => connect(port, 400))
      silent.close()
      return [r.error?.includes('no answer within 0.4 s') && r.ms >= 350 && r.ms < 1500, r]
    }],
    ['a page list that never comes', withFake({ json: 'stall' }, async (port) => {
      const r = await timed(() => connect(port, 400))
      return [r.error?.includes('no answer within 0.4 s') && r.ms < 1500, r]
    })],
    ['a page socket that never opens', withFake({ page: 'stall' }, async (port) => {
      const r = await timed(() => connect(port, 400))
      return [r.error?.includes("the page's socket") && r.ms < 1500, r]
    })],
    ['a request never answered', withFake({ page: 'silent' }, async (port) => {
      const p = await connect(port)
      const r = await timed(() => p.send('Page.enable', {}, 300))
      p.close()
      return [r.error?.includes('Page.enable: no answer within 0.3 s') && r.ms >= 250 && r.ms < 1500, r]
    })],
    ['a connection closed during a request, and the requests after it', withFake({ page: 'close' }, async (port) => {
      const p = await connect(port)
      const during = await timed(() => p.send('Page.enable'))
      const after = await timed(() => p.send('Page.enable'))
      return [during.error?.includes('connection was lost') && during.ms < 1500 && after.error?.includes('connection was lost') && after.ms < 100, { during, after }]
    })],
    ['a poll answered after its wait ended', withFake({ replyAfter: 600 }, async (port) => {
      const p = await connect(port)
      const r = await timed(() => until((ms) => p.state(ms), () => true, 'the state', 300))
      await sleep(500)
      const next = await timed(() => p.eval('next', 2000))
      p.close()
      return [r.error?.includes('while waiting for the state') && r.ms < 550 && next.value === 'next', { r, next }]
    })],
    ['settled when the page stops answering', withFake({ page: 'silent' }, async (port) => {
      const p = await connect(port)
      const r = await timed(() => settled((ms) => p.eval('x', ms), () => false, 300))
      p.close()
      return [r.error?.includes('no answer') && r.ms < 600, r]
    })],
    ['a poll answered in time', withFake({}, async (port) => {
      const p = await connect(port)
      const r = await timed(() => until((ms) => p.state(ms), (value) => value === 'window.__compass.state()', 'the state', 1000))
      p.close()
      return [r.value === 'window.__compass.state()', r]
    })],
    ['a socket opened after its deadline, before the timer', withFake({}, (port) =>
      withSocket({ busyFor: 600 }, async (sockets) => {
        const r = await timed(() => connect(port, 300))
        const closed = sockets[0]?.closed ?? 'no socket was created'
        return [r.error?.includes("the page's socket: no answer within") && closed === true, { r, closed }]
      }))],
    ['a reply handled after its deadline, before the timer', withFake({}, (port) =>
      withSocket({}, async (sockets) => {
        const p = await connect(port)
        const reply = p.send('Page.enable', {}, 20)
        block(60)
        sockets[0].onmessage({ data: JSON.stringify({ id: sockets[0].sent.id, result: {} }) })
        const r = await timed(() => reply)
        return [r.error?.includes('Page.enable: no answer within'), r]
      }))],
    ['a poll that matches after its wait ended', async () => {
      const r = await timed(() => until(slowAfter(0), () => true, 'the state', 30))
      return [r.error?.includes('timed out waiting for the state') && r.error.includes(': null'), r]
    }],
    ['settled keeps only what it read in time', async () => {
      const kept = await timed(() => settled(slowAfter(1), (value) => value > 1, 80))
      const none = await timed(() => settled(slowAfter(0), () => true, 30))
      return [kept.value === 1 && none.error?.includes('nothing was read within'), { kept, none }]
    }],
    ['a last poll cut short by the deadline', async () => {
      const get = lastPoll(() => Object.assign(new Error('no answer'), { timedOut: true }))
      const kept = await timed(() => settled(get, () => false, 150))
      const waited = await timed(() => until(get, () => false, 'the state', 150))
      return [kept.value === 'read' && waited.error?.includes('timed out waiting for the state') && waited.error.includes('"read"'), { kept, waited }]
    }],
    ['a connection lost on the last poll', async () => {
      const get = lastPoll(() => new Error('the DevTools connection was lost'))
      const kept = await timed(() => settled(get, () => false, 150))
      const waited = await timed(() => until(get, () => false, 'the state', 150))
      return [kept.error?.includes('connection was lost') && waited.error?.includes('while waiting for the state: the DevTools connection was lost'), { kept, waited }]
    }],
    ['a show no launcher answers', async () => {
      const r = await timed(() => showWindow(node, forever, 500))
      return [r.error?.includes('no launcher was running') && r.ms < 3000, r]
    }],
    ['a show the launcher answers', async () => {
      const r = await timed(() => showWindow(node, ['-e', 'process.exit(0)']))
      return [r.error === undefined, r]
    }],
    ['a show that fails', async () => {
      const r = await timed(() => showWindow(node, ['-e', 'process.exit(2)']))
      return [r.error?.includes('exit 2'), r]
    }],
    ['a helper that never ends', async () => {
      const r = await timed(() => run(node, forever, 'the helper', { timeout: 500 }))
      return [r.error?.includes('the helper did not finish within 0.5 s') && r.ms < 3000, r]
    }],
  ]
  let failures = 0
  for (const [name, test] of cases) {
    const [ok, detail] = await test()
    if (!ok) failures++
    console.log(`${ok ? 'ok  ' : 'FAIL'} ${name}: ${JSON.stringify(detail)}`)
  }
  return failures
}

function regionSelfTest() {
  const layout = ({ scale = 1, screen = [1366, 768], left, top, awareness = PER_MONITOR_AWARE, dpi = Math.round(scale * 96), width = Math.round(680 * scale) }) => ({
    awareness,
    dpi,
    screen: { left: 0, top: 0, right: screen[0], bottom: screen[1] },
    frame: { left: left - 1, top: top - 1, right: left + width + 1, bottom: top + Math.round(56 * scale) + 1 },
    client: { left, top, width, height: Math.round(56 * scale) },
  })
  const band = (rect, scale, rows) => {
    const expandedHeight = Math.round((112 + 40 * rows) * scale)
    const inset = Math.round(5 * scale)
    return { expandedHeight, need: { x: rect.client.left + inset, y: rect.client.top, width: rect.client.width - 2 * inset, height: expandedHeight + Math.round(64 * scale) } }
  }
  const bar = (rect, scale) => ({ x: rect.client.left + Math.round(6 * scale), y: rect.client.top + Math.round(6 * scale), width: Math.round(360 * scale), height: Math.round(44 * scale) })
  const attempt = (rect, scale, options) => {
    try {
      return { region: captureRegion(rect, { scale, pageWidth: 680, what: 'the check', ...options }) }
    } catch (error) {
      return { error: error.message }
    }
  }
  const vm = layout({ left: 351, top: 159 })
  const wide = layout({ scale: 2, screen: [1920, 1080], left: 280, top: 160 })
  const narrow = layout({ scale: 2, left: 3, top: 160 })
  const onTheRight = layout({ left: 2000, top: 159, screen: [1920, 1080] })
  const wider = layout({ scale: 2.25, left: 0, top: 160 })
  const fits = (r, rect) => r.region && r.region.x >= rect.screen.left && r.region.y >= rect.screen.top && r.region.x + r.region.w <= rect.screen.right && r.region.y + r.region.h <= rect.screen.bottom
  const even = (r) => r.region && r.region.w % 2 === 0 && r.region.h % 2 === 0
  const cases = [
    ['100 % on the VM: the region measured there, ending at the band', () => attempt(vm, 1, band(vm, 1, 8)), (r) => JSON.stringify(r.region) === JSON.stringify({ x: 318, y: 126, w: 746, h: 530 })],
    ['1920x1080 at 200 %, 8 rows: no room for the band below', () => attempt(wide, 2, band(wide, 2, 8)), (r) => r.error?.includes('needs 72 px more below')],
    ['1920x1080 at 200 %, 7 rows: fits', () => attempt(wide, 2, band(wide, 2, 7)), (r) => fits(r, wide) && even(r) && r.region.y + r.region.h >= 160 + 784 + 128],
    ['1920x1080 at 200 %, the bar sample: fits, clipped to the screen', () => attempt(wide, 2, { expandedHeight: 864, need: bar(wide, 2) }), (r) => fits(r, wide) && even(r) && r.region.y + r.region.h === 1080],
    ['1366 px at 200 %, 3 px each side: the bar sample fits', () => attempt(narrow, 2, { expandedHeight: 864, need: bar(narrow, 2) }), (r) => fits(r, narrow) && r.region.x === 0],
    ['1366 px at 200 %: the band fits within the client', () => attempt(narrow, 2, band(narrow, 2, 1)), (r) => fits(r, narrow) && even(r)],
    ['1366 px at 225 %, a launcher wider than the screen: the bar sample fits', () => attempt(wider, 2.25, { expandedHeight: 972, need: bar(wider, 2.25) }), (r) => fits(r, wider) && even(r) && r.region.x === 0 && r.region.x + r.region.w >= 824],
    ['1366 px at 225 %: the resize columns do not', () => attempt(wider, 2.25, band(wider, 2.25, 1)), (r) => r.error?.includes('px more right of the launcher')],
    ['a launcher on another monitor', () => attempt(onTheRight, 1, band(onTheRight, 1, 8)), (r) => r.error?.includes('cursor on the primary monitor')],
    ['a DPI-unaware launcher', () => attempt(layout({ left: 351, top: 159, awareness: 0 }), 1, band(vm, 1, 8)), (r) => r.error?.includes('not per-monitor DPI aware')],
    ['a page scale its window does not have', () => attempt(layout({ left: 351, top: 159, dpi: 144 }), 1, band(vm, 1, 8)), (r) => r.error?.includes('does not match')],
    ['a client area wider than its page at that scale', () => attempt(layout({ left: 100, top: 159, width: 1020 }), 1, band(vm, 1, 8)), (r) => r.error?.includes('1020 px wide')],
  ]
  let failures = 0
  for (const [name, work, expected] of cases) {
    const result = work()
    const ok = Boolean(expected(result))
    if (!ok) failures++
    console.log(`${ok ? 'ok  ' : 'FAIL'} ${name}: ${JSON.stringify(result)}`)
  }
  return failures
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const failures = regionSelfTest() + (await backdropSelfTest()) + (await connectionSelfTest())
  process.exitCode = failures === 0 ? 0 : 1
}
