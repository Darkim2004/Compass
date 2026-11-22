// The window's resizes as they reach the screen (issue #69): records the
// window growing and collapsing with FFmpeg's Desktop Duplication source
// (ddagrab, at the monitor's rate) over a solid green backdrop, and measures
// every transition from the frames:
//
// - the window's height per frame, from a column 5 px inside its left edge;
// - how much of it is painted: rows that match the steady expanded window.
//   The rest is window without the page in it (an unpainted area shows the
//   backdrop through, darkened);
// - the bar's rows against the steady state, for flicker;
// - refreshes that showed nothing new during a transition (stalls);
// - in the page: the keystroke to its paint, and requestAnimationFrame
//   intervals during the transition.
//
// It writes summary.json, contact sheets of the first expansion and collapse
// (expand-frames.png, collapse-frames.png), capture.mp4 and capture-slow.mp4
// (ten times slower) to the output folder. The backdrop and the window are
// on the desktop while it runs: leave that part of the screen alone.
//
//   node resize.mjs [label] [out dir] [cycles]   (after start.ps1; FFmpeg on
//   PATH or in FFMPEG; RESIZE_RATE, the monitor's refresh rate, 75 by default)
//   RESIZE_ANALYZE_ONLY=1 analyses the capture already in the folder again.
import { spawn, spawnSync } from 'node:child_process'
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { connect, sleep, TEST } from './lib.mjs'

const [label = 'resize', out = join(TEST, 'resize', label), cyclesText = '6'] = process.argv.slice(2)
const CYCLES = Number(cyclesText)
const FFMPEG = process.env.FFMPEG ?? 'ffmpeg'
const RATE = Number(process.env.RESIZE_RATE ?? 75)
const QUERY = 'note'
mkdirSync(out, { recursive: true })

const script = (name) => fileURLToPath(new URL(name, import.meta.url))
const powershell = (name, args) => ['-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', script(name), ...args]
const video = join(out, 'capture.mkv')
const runFile = join(out, 'run.json')
const { scale, client, region, triggers } = process.env.RESIZE_ANALYZE_ONLY
  ? JSON.parse(readFileSync(runFile, 'utf8'))
  : await capture()
const px = (logical) => Math.round(logical * scale)

async function capture() {
  const pid = readFileSync(join(TEST, 'ui.pid'), 'utf8').trim()
  const p = await connect()
  p.show()
  await sleep(600)
  await p.eval(`window.__compass.replay([''])`)
  await sleep(400)
  const scale = await p.eval('devicePixelRatio')
  const found = spawnSync('powershell', powershell('winrect.ps1', ['-ProcessId', pid]), { encoding: 'utf8', windowsHide: true })
  if (found.status !== 0) throw new Error(found.stderr)
  const rect = JSON.parse(found.stdout.trim())
  const client = rect.client
  const expanded = await p.eval(`(async () => { await window.__compass.replay([${JSON.stringify(QUERY)}]); await new Promise(r => setTimeout(r, 300)); return innerHeight })()`)
  await p.eval(`window.__compass.replay([''])`)
  await sleep(300)

  // The window, 32 px around it, and room below for the expanded height.
  const region = {
    x: rect.frame.left - 32,
    y: rect.frame.top - 32,
    w: (rect.frame.right - rect.frame.left + 64) & ~1,
    h: (Math.round(expanded * scale) + (client.top - rect.frame.top) + 96) & ~1,
  }
  // Wider than the capture by more than the Acrylic's blur.
  const backdrop = spawn('powershell', powershell('backdrop.ps1', ['-X', String(region.x - 200), '-Y', String(region.y - 200), '-Width', String(region.w + 400), '-Height', String(region.h + 400)]), {
    stdio: 'ignore',
    windowsHide: true,
  })
  await sleep(1500)
  p.show() // the launcher active again, so that its Acrylic is on
  await sleep(800)

  const ffmpeg = spawn(FFMPEG, ['-hide_banner', '-loglevel', 'error', '-y', '-f', 'lavfi', '-i',
    `ddagrab=output_idx=0:framerate=${RATE}:draw_mouse=0:video_size=${region.w}x${region.h}:offset_x=${region.x}:offset_y=${region.y}`,
    '-t', String(2.5 + CYCLES * 1.8), '-vf', 'hwdownload,format=bgra', '-c:v', 'libx264rgb', '-crf', '0', '-preset', 'ultrafast', video], { stdio: ['ignore', 'ignore', 'pipe'] })
  let errors = ''
  ffmpeg.stderr.on('data', (chunk) => (errors += chunk))
  const captured = new Promise((resolve) => ffmpeg.on('exit', resolve))
  await sleep(1500)

  const triggers = []
  const recordFrames = `window.__frames = []; (function loop(t) { window.__frames.push(t); if (window.__frames.length < 75) requestAnimationFrame(loop) })(performance.now())`
  for (let cycle = 0; cycle < CYCLES; cycle++) {
    for (const text of [QUERY, '']) {
      await p.eval(recordFrames)
      const [sample] = await p.eval(`window.__compass.replay([${JSON.stringify(text)}])`)
      await sleep(800)
      const frames = await p.eval('window.__frames')
      const intervals = frames.slice(1).map((t, i) => t - frames[i])
      triggers.push({ kind: text === '' ? 'collapse' : 'expand', paint: sample.ms, status: sample.status, maxFrame: Math.max(...intervals), longFrames: intervals.filter((d) => d > 1.5 * (1000 / RATE)).length })
      await sleep(100)
    }
  }
  const exitCode = await captured
  spawnSync('taskkill', ['/PID', String(backdrop.pid), '/T', '/F'], { stdio: 'ignore' })
  p.close()
  if (exitCode !== 0) throw new Error(`ffmpeg failed: ${errors}`)
  const run = { scale, client, region, triggers }
  writeFileSync(runFile, JSON.stringify(run, null, 2))
  return run
}

// The analysed column, 5 px inside the client's left edge, from the client's
// top. Every captured frame as it came (no padding to a constant rate), with
// its time: ddagrab gives no frame for a refresh in which nothing changed.
const columnX = client.left + px(5) - region.x
const topY = client.top - region.y
const rows = region.h - topY
const raw = spawnSync(FFMPEG, ['-hide_banner', '-loglevel', 'error', '-i', video, '-fps_mode', 'passthrough', '-vf', `crop=1:${rows}:${columnX}:${topY}`, '-f', 'rawvideo', '-pix_fmt', 'rgb24', '-'], { maxBuffer: 1 << 30 })
if (raw.status !== 0) throw new Error(String(raw.stderr))
const frameCount = raw.stdout.length / (rows * 3)
const probe = spawnSync(FFMPEG.replace(/ffmpeg(\.exe)?$/i, 'ffprobe$1'), ['-v', 'error', '-select_streams', 'v:0', '-show_entries', 'frame=pts_time', '-of', 'csv=p=0', video], { encoding: 'utf8', maxBuffer: 1 << 26 })
const times = probe.stdout.trim().split(/\r?\n/).map((line) => Number(line) * 1000)
if (times.length !== frameCount) throw new Error(`${times.length} timestamps for ${frameCount} frames`)
const PERIOD = 1000 / RATE
const pixel = (f, y) => {
  const i = (f * rows + y) * 3
  return [raw.stdout[i], raw.stdout[i + 1], raw.stdout[i + 2]]
}
// The backdrop and its shadow: no red and no blue (the window always has some).
const outside = ([r, , b]) => r < 9 && b < 9
// The window's bottom edge: from the backdrop at the bottom, up through the
// shadow, which darkens toward the edge, to where it stops darkening. Above
// it is the window, painted or not (an unpainted part is pure green too).
const heightOf = (f) => {
  let y = rows - 1
  while (y > 0 && outside(pixel(f, y - 1)) && pixel(f, y - 1)[1] <= pixel(f, y)[1] + 1) y--
  return y
}
const heights = Array.from({ length: frameCount }, (_, f) => heightOf(f))

// The steady states: the tallest and shortest heights, held for a while.
const sorted = [...heights].sort((a, b) => a - b)
const barHeight = sorted[Math.floor(sorted.length * 0.05)]
const tallHeight = sorted[Math.floor(sorted.length * 0.95)]
const expandedRef = heights.findIndex((h, f) => f > 2 && Math.abs(h - tallHeight) <= 1 && Math.abs(heights[f - 1] - tallHeight) <= 1 && Math.abs(heights[f - 2] - tallHeight) <= 1)
const barRef = heights.findIndex((h, f) => f > 2 && Math.abs(h - barHeight) <= 1 && Math.abs(heights[f - 1] - barHeight) <= 1)
const close = (a, b, tolerance = 14) => Math.abs(a[0] - b[0]) <= tolerance && Math.abs(a[1] - b[1]) <= tolerance && Math.abs(a[2] - b[2]) <= tolerance
const painted = (f, height) => {
  let y = 0
  while (y < height && close(pixel(f, y), pixel(expandedRef, y))) y++
  return y
}
const barRows = Math.min(px(56) - 2, barHeight - 2)
const barDisturbed = (f) => {
  let bad = 0
  for (let y = 0; y < barRows; y++) if (!close(pixel(f, y), pixel(barRef, y))) bad++
  return bad
}

// Transitions: from a steady height to another one, held 3 frames.
const transitions = []
let f = 1
while (f < frameCount - 3) {
  if (Math.abs(heights[f] - heights[f - 1]) <= 2) {
    f++
    continue
  }
  const from = heights[f - 1]
  let end = f
  while (end < frameCount - 3 && !(heights[end] === heights[end + 1] && heights[end] === heights[end + 2])) end++
  const to = heights[end]
  if (Math.abs(to - from) > px(40)) {
    const frames = []
    for (let g = f - 1; g <= end + 1; g++) {
      const h = heights[g]
      frames.push({ frame: g, height: h, unpainted: Math.max(0, h - painted(g, h)), barDisturbed: barDisturbed(g) })
    }
    const middle = frames.slice(1, -1)
    // Refreshes between the first changed frame and the final one that
    // showed nothing new: a missing frame, or the same height again.
    let stalls = 0
    for (let g = f + 1; g <= end; g++) {
      stalls += Math.max(0, Math.round((times[g] - times[g - 1]) / PERIOD) - 1)
      if (heights[g] === heights[g - 1]) stalls++
    }
    transitions.push({
      kind: to > from ? 'expand' : 'collapse',
      from,
      to,
      firstFrame: f,
      frames: end - f + 1,
      ms: times[end] - times[f - 1],
      distinctHeights: new Set(middle.map((x) => x.height)).size,
      stalls,
      maxJump: Math.max(...middle.map((x, i) => Math.abs(x.height - (i === 0 ? from : middle[i - 1].height)))),
      maxUnpainted: Math.max(...frames.map((x) => x.unpainted)),
      framesUnpainted: frames.filter((x) => x.unpainted > 2).length,
      framesBarDisturbed: frames.filter((x) => x.barDisturbed > 2).length,
      trace: frames.map((x) => `${(times[x.frame] - times[f - 1]).toFixed(0)}ms:${x.height}/${x.unpainted}`).join(' '),
    })
  }
  f = end + 1
}
writeFileSync(join(out, 'summary.json'), JSON.stringify({ label, scale, rate: RATE, region, frameCount, barHeight, tallHeight, transitions, triggers }, null, 2))

// Contact sheets of the first expansion and collapse, frame by frame.
for (const kind of ['expand', 'collapse']) {
  const t = transitions.find((x) => x.kind === kind)
  if (!t) continue
  const first = Math.max(0, t.firstFrame - 1)
  const count = Math.min(t.frames + 3, 16)
  spawnSync(FFMPEG, ['-hide_banner', '-loglevel', 'error', '-y', '-i', video, '-vf',
    `select='between(n\\,${first}\\,${first + count - 1})',tile=${Math.min(count, 8)}x${Math.ceil(count / 8)}:padding=6:color=white`,
    '-frames:v', '1', '-update', '1', join(out, `${kind}-frames.png`)])
}
spawnSync(FFMPEG, ['-hide_banner', '-loglevel', 'error', '-y', '-i', video, '-c:v', 'libx264', '-pix_fmt', 'yuv420p', '-crf', '16', join(out, 'capture.mp4')])
spawnSync(FFMPEG, ['-hide_banner', '-loglevel', 'error', '-y', '-i', video, '-vf', 'setpts=10*PTS', '-r', '30', '-c:v', 'libx264', '-pix_fmt', 'yuv420p', '-crf', '16', join(out, 'capture-slow.mp4')])

const mean = (values) => (values.length ? values.reduce((a, b) => a + b, 0) / values.length : NaN)
const max = (values) => (values.length ? Math.max(...values) : NaN)
console.log(`${label}: scale ${scale}, ${frameCount} frames, heights ${barHeight}..${tallHeight} px, ${transitions.length} transitions`)
for (const kind of ['expand', 'collapse']) {
  const list = transitions.filter((t) => t.kind === kind)
  const pages = triggers.filter((t) => t.kind === kind)
  console.log(
    `  ${kind.padEnd(8)} n=${list.length} on screen ${mean(list.map((t) => t.ms)).toFixed(0)} ms (max ${max(list.map((t) => t.ms)).toFixed(0)})` +
      `, stalls mean ${mean(list.map((t) => t.stalls)).toFixed(1)} max ${max(list.map((t) => t.stalls))}, largest step ${max(list.map((t) => t.maxJump))} px` +
      `, unpainted max ${max(list.map((t) => t.maxUnpainted))} px in ${mean(list.map((t) => t.framesUnpainted)).toFixed(1)} frames` +
      `, bar disturbed in ${mean(list.map((t) => t.framesBarDisturbed)).toFixed(1)} frames` +
      ` | paint ${mean(pages.map((t) => t.paint)).toFixed(1)} ms, longest page frame ${max(pages.map((t) => t.maxFrame)).toFixed(1)} ms, long frames ${mean(pages.map((t) => t.longFrames)).toFixed(1)}`,
  )
}
