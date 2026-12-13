import { spawn, spawnSync } from 'node:child_process'
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { captureRegion, connect, isMatte, sleep, startBackdrop, TEST, tintProblem, warmUpBackdrop, windowRect } from './lib.mjs'

const [label = 'resize', out = join(TEST, 'resize', label), cyclesText = '6'] = process.argv.slice(2)
const CYCLES = Number(cyclesText)
const FFMPEG = process.env.FFMPEG ?? 'ffmpeg'
const RATE = Number(process.env.RESIZE_RATE ?? 75)
const QUERY = 'note'
const EDGE_ROWS = 3
const EDGE_AGREEMENT = 2
const MAX_PAUSE = 8
// Backdrop below the expanded window, past its shadow (about 57 px): the bottom row must be pure matte.
const BELOW = 64
const BAR_HEIGHT = 56
const EMPTY_LIST_HEIGHT = 112
const ROW_HEIGHT = 40

const rowsAt = (height) => Math.round((height - EMPTY_LIST_HEIGHT) / ROW_HEIGHT)
if (process.env.RESIZE_SELF_TEST) {
  selfTest()
  process.exit(process.exitCode ?? 0)
}
mkdirSync(out, { recursive: true })

const video = join(out, 'capture.mkv')
const runFile = join(out, 'run.json')
const { scale, client, region, triggers, capacity = null, shown = null, problems: captureProblems = [] } = process.env.RESIZE_ANALYZE_ONLY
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
  const [scale, pageWidth] = await p.eval('[devicePixelRatio, innerWidth]')
  const rect = windowRect(pid)
  const client = rect.client
  const measured = await p.eval(`(async () => {
    await window.__compass.replay([${JSON.stringify(QUERY)}])
    await new Promise((r) => setTimeout(r, 300))
    const state = window.__compass.state()
    return { height: innerHeight, results: state.rows.length, status: state.status }
  })()`)
  if (measured.status !== 'ok' || measured.results === 0 || measured.height - BAR_HEIGHT <= ROW_HEIGHT) {
    throw new Error(`'${QUERY}' did not expand the window: ${JSON.stringify(measured)}`)
  }
  const capacity = rowsAt(measured.height)
  const shown = Math.min(capacity, measured.results)
  await p.eval(`window.__compass.replay([''])`)
  await sleep(300)

  const inset = Math.round(5 * scale)
  const expandedHeight = Math.round(measured.height * scale)
  const need = { x: client.left + inset, y: client.top, width: client.width - 2 * inset, height: expandedHeight + Math.round(BELOW * scale) }
  const region = captureRegion(rect, { scale, pageWidth, expandedHeight, need, what: `resize.mjs (${capacity} rows)` })
  const backdrop = await startBackdrop(region, rect, pid)
  await warmUpBackdrop(p)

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
  const problems = await backdrop.finish()
  p.close()
  if (exitCode !== 0) throw new Error(`ffmpeg failed: ${errors}`)
  const run = { scale, client, region, capacity, shown, triggers, problems }
  writeFileSync(runFile, JSON.stringify(run, null, 2))
  return run
}

function analyse({ rows, frameCount, times, left, right, triggers, px, rate }) {
  const PERIOD = 1000 / rate
  const outside = ([r, , b]) => r < 9 && b < 9
  const heightIn = (pixel, f) => {
    let y = rows - 1
    while (y > 0 && outside(pixel(f, y - 1)) && pixel(f, y - 1)[1] <= pixel(f, y)[1] + 1) y--
    return y
  }
  const heights = Array.from({ length: frameCount }, (_, f) => heightIn(left, f))

  const sorted = [...heights].sort((a, b) => a - b)
  const barHeight = sorted[Math.floor(sorted.length * 0.05)]
  const tallHeight = sorted[Math.floor(sorted.length * 0.95)]
  const expandedRef = heights.findIndex((h, f) => f > 2 && Math.abs(h - tallHeight) <= 1 && Math.abs(heights[f - 1] - tallHeight) <= 1 && Math.abs(heights[f - 2] - tallHeight) <= 1)
  const barRef = heights.findIndex((h, f) => f > 2 && Math.abs(h - barHeight) <= 1 && Math.abs(heights[f - 1] - barHeight) <= 1)
  const close = (a, b, tolerance = 14) => Math.abs(a[0] - b[0]) <= tolerance && Math.abs(a[1] - b[1]) <= tolerance && Math.abs(a[2] - b[2]) <= tolerance
  const painted = (f, height) => {
    let y = 0
    while (y < height && close(left(f, y), left(expandedRef, y))) y++
    return y
  }
  const resting = (h) => Math.abs(h - barHeight) <= 2 || Math.abs(h - tallHeight) <= 2
  const barRows = Math.min(px(56) - 2, barHeight - 2)
  const barDisturbed = (f) => {
    let bad = 0
    for (let y = 0; y < barRows; y++) if (!close(left(f, y), left(barRef, y))) bad++
    return bad
  }

  const near = (a, b) => Math.abs(a - b) <= 2
  // At a resting height the window has arrived when three frames agree; short of one, a hold is within the same 2 px it is measured with,
  // unless every frame moves on towards where the window is going, as an easing's last frames do.
  const stopped = (g, direction) => {
    if (resting(heights[g])) return heights[g] === heights[g + 1] && heights[g] === heights[g + 2]
    const onward = direction * (heights[g + 1] - heights[g]) > 0 && direction * (heights[g + 2] - heights[g + 1]) > 0
    return near(heights[g + 1], heights[g]) && near(heights[g + 2], heights[g]) && !onward
  }
  const transitions = []
  const holds = []
  const truncated = []
  const measured = new Set()
  let f = 1
  while (f < frameCount - 3) {
    if (near(heights[f], heights[f - 1])) {
      f++
      continue
    }
    const from = heights[f - 1]
    const direction = Math.sign(heights[f] - from)
    let end = f
    const held = []
    for (;;) {
      while (end < frameCount - 3 && !stopped(end, direction)) end++
      if (resting(heights[end])) break
      if (end >= frameCount - 3) {
        truncated.push({ frame: f, height: heights[end] })
        break
      }
      // Short of the bar's or the expanded height, a short hold is a stall of this transition and a long one a problem.
      let still = end
      while (still < frameCount - 1 && near(heights[still + 1], heights[end])) still++
      if (still - end + 1 > MAX_PAUSE || still + 1 >= frameCount - 3) {
        holds.push({ frame: end, height: heights[end], frames: still - end + 1 })
        break
      }
      held.push([end, still])
      end = still + 1
    }
    const to = heights[end]
    if (resting(to) && Math.abs(to - from) > px(40)) {
      const frames = []
      for (let g = f - 1; g <= end + 1; g++) {
        const h = heights[g]
        frames.push({ frame: g, height: h, unpainted: Math.max(0, h - painted(g, h)), barDisturbed: barDisturbed(g) })
        measured.add(g)
      }
      const middle = frames.slice(1, -1)
      const inHold = (g) => held.some(([first, last]) => g > first && g <= last)
      let stalls = 0
      let furthest = heights[f]
      for (let g = f + 1; g <= end; g++) {
        stalls += Math.max(0, Math.round((times[g] - times[g - 1]) / PERIOD) - 1)
        if (heights[g] === heights[g - 1] || (inHold(g) && direction * (heights[g] - furthest) <= 0)) stalls++
        if (direction * (heights[g] - furthest) > 0) furthest = heights[g]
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

  const problems = []
  const backdropOrShadow = ([r, g, b]) => outside([r, g, b]) && g >= 60
  // A window grown before its page painted shows one flat colour down to its edge in both columns: counted as unpainted, in a transition only.
  const flatTo = (column, g, y, colour) => {
    let end = y
    while (end + 1 < heights[g] && close(column(g, end + 1), colour, 2)) end++
    return end
  }
  const unpaintedBandEnd = (g, y) => {
    const colour = left(g, y)
    if (!measured.has(g) || isMatte(...colour) || !close(right(g, y), colour, 2) || (y > 0 && close(right(g, y - 1), colour, 2))) return -1
    const end = flatTo(left, g, y, colour)
    return end > y && end >= heights[g] - 2 && Math.abs(flatTo(right, g, y, colour) - end) <= px(EDGE_AGREEMENT) ? end : -1
  }
  const covered = { bottom: [], inside: [], apart: [] }
  for (let g = 0; g < frameCount; g++) {
    if (!isMatte(...left(g, rows - 1))) covered.bottom.push(g)
    for (let y = 0; y < heights[g] - px(EDGE_ROWS); y++) {
      if (!backdropOrShadow(left(g, y))) continue
      const band = unpaintedBandEnd(g, y)
      if (band < 0) {
        covered.inside.push(g)
        break
      }
      y = band
    }
    if (Math.abs(heightIn(right, g) - heights[g]) > px(EDGE_AGREEMENT)) covered.apart.push(g)
  }
  const lookChanged = (frame) =>
    Math.abs(heights[frame] - barHeight) <= 1 ? barDisturbed(frame) > 2 : heights[frame] - painted(frame, heights[frame]) > 2
  const changedBefore = transitions.map((t) => t.firstFrame - 1).filter(lookChanged)
  const still = new Set([0, barRef, expandedRef, ...transitions.map((t) => t.firstFrame - 1)])
  for (let g = 0; g < frameCount; g++) if (!measured.has(g) && resting(heights[g])) still.add(g)
  const tint = tintProblem(still, (g) => left(g, px(28))) ?? tintProblem(still, (g) => right(g, px(28)))
  if (tint) problems.push(tint)
  const listed = (frames) => `${frames.length} frames (the first ${(times[frames[0]] - times[0]).toFixed(0)} ms into the capture)`
  if (covered.bottom.length) problems.push(`the backdrop was not seen below the window in ${listed(covered.bottom)}`)
  if (covered.inside.length) problems.push(`backdrop green above the measured edge, so something covered the column, in ${listed(covered.inside)}`)
  if (covered.apart.length) problems.push(`the left and right columns disagree on the height in ${listed(covered.apart)}`)
  for (const cut of truncated) {
    problems.push(`the capture ended during a transition that started ${(times[cut.frame] - times[0]).toFixed(0)} ms into it, at ${cut.height} px`)
  }
  for (const hold of holds) {
    problems.push(
      `the window held ${hold.frames} frames at ${hold.height} px, between the bar's ${barHeight} and the expanded ${tallHeight} px, ` +
        `${(times[hold.frame] - times[0]).toFixed(0)} ms into the capture`,
    )
  }
  if (changedBefore.length) {
    problems.push(
      `the still window differs from its first look before ${changedBefore.length} transitions (the first ${(times[changedBefore[0]] - times[0]).toFixed(0)} ms into the capture): ` +
        'the Acrylic sample or the foreground window may have changed',
    )
  }
  const expected = triggers.map((t) => t.kind).join(' ')
  const found = transitions.map((t) => t.kind).join(' ')
  if (found !== expected) problems.push(`found ${transitions.length} transitions (${found || 'none'}) for ${triggers.length} triggers (${expected})`)
  return { barHeight, tallHeight, transitions, problems }
}

function selfTest() {
  const rows = 500
  const WINDOW = [18, 92, 18]
  const BLACK = [0, 0, 0]
  const RED = [220, 0, 0]
  const heights = []
  const hold = (h, n) => heights.push(...Array(n).fill(h))
  const move = (from, to, n) => heights.push(...Array.from({ length: n }, (_, i) => Math.round(from + ((to - from) * (i + 1)) / n)))
  hold(56, 20)
  for (let cycle = 0; cycle < 2; cycle++) {
    move(56, 432, 11)
    hold(432, 30)
    move(432, 56, 12)
    hold(56, 30)
  }
  const EXPANDING = 23
  const triggers = ['expand', 'collapse', 'expand', 'collapse'].map((kind) => ({ kind }))
  const column = (heightOf, cover) => (f, y) => cover(f, y) ?? (y < heightOf(f) ? WINDOW : [0, Math.min(200, 140 + y - heightOf(f)), 0])
  const none = () => undefined
  const run = (heightOf, coverLeft, coverRight = coverLeft) =>
    analyse({
      rows,
      frameCount: heights.length,
      times: heights.map((_, f) => (f * 1000) / RATE),
      left: column(heightOf, coverLeft),
      right: column(heightOf, coverRight),
      triggers,
      px: (v) => v,
      rate: RATE,
    })
  const real = (f) => heights[f]
  const COLLAPSING = 64
  const COLLAPSE_START = 61
  const COLLAPSE_END = 72
  const analyseList = (list, expected = triggers) =>
    analyse({
      rows,
      frameCount: list.length,
      times: list.map((_, f) => (f * 1000) / RATE),
      left: column((f) => list[f], none),
      right: column((f) => list[f], none),
      triggers: expected,
      px: (v) => v,
      rate: RATE,
    })
  const inserted = (at, added) => [...heights.slice(0, at), ...added, ...heights.slice(at)]
  const eased = heights.flatMap((h, f) => (h === 56 && heights[f - 1] === 87 ? [62, 59, 58, 57, 56] : [h]))
  const pausedFor = (frames, at = COLLAPSING, height = heights[at]) => analyseList(inserted(at, Array(frames - 1).fill(height)))
  const strip = (colour) => (f, y) => (f === EXPANDING && y >= 260 && y < 300 ? colour : undefined)
  const unpainted = (from, to, frame = EXPANDING) => (f, y) => (f !== frame || y < from || y >= heights[f] ? undefined : y < to - 1 ? [0, 163, 0] : y === heights[f] - 1 ? [0, 147, 0] : undefined)
  const cases = [
    ['a clean capture', run(real, none), true],
    ['one frame of an expansion covered in black below the edge, the bottom still green', run(real, strip(BLACK)), false],
    ['the same in red', run(real, strip(RED)), false],
    ['a black strip in the shadow just under the edge', run(real, (f, y) => (f === EXPANDING && y >= heights[f] + 10 && y < heights[f] + 40 ? BLACK : undefined)), false],
    ['a narrow cover over the edge of the left column only', run(real, (f, y) => (f === EXPANDING && y >= 180 && y < 280 ? RED : undefined), none), false],
    ['the bottom covered for three frames', run(real, (f, y) => (f >= 70 && f < 73 && y >= 470 ? BLACK : undefined)), false],
    ['all green: the launcher behind the backdrop', run(() => 0, none), false],
    ['the same terminal tint throughout', run(real, (f, y) => (y < heights[f] ? [44, 52, 48] : undefined)), false],
    ['a switch to the backdrop after the first expansion', run(real, (f, y) => (f < 30 && y < heights[f] ? [37, 50, 108] : undefined)), false],
    ['green lost on the right after the last collapse', run(real, none, (f, y) => (f > heights.length - 5 && y < heights[f] ? [44, 52, 48] : undefined)), false],
    ['a frame of an expansion grown before its page painted, as captured: measured as unpainted', run(real, unpainted(heights[EXPANDING] - 60, heights[EXPANDING])), true, (r) => r.transitions[0].maxUnpainted >= 60],
    ['the same flat band stopping short of the edge', run(real, unpainted(heights[EXPANDING] - 60, heights[EXPANDING] - 20)), false],
    ['a collapse pausing three frames half way, as captured: one transition, with the pause in its stalls', pausedFor(3), true, (r) => r.transitions[1].stalls >= 2 && r.transitions[1].to === 56],
    ['a collapse pausing ten frames half way: refused', pausedFor(10), false],
    ['a collapse moving 5 px, then still for ten frames, then going on: refused', pausedFor(11, COLLAPSE_START, 427), false],
    ['a collapse still for ten frames 5 px above the bar, then ending: refused', pausedFor(11, COLLAPSE_END, 61), false],
    [
      'a flat strip over the left column only, down to the last row checked',
      run(real, (f, y) => (f === EXPANDING && y >= heights[f] - 60 && y < heights[f] - 3 ? [0, 100, 0] : undefined), none),
      false,
    ],
    ['the captured band in both columns on a steady bar after the last collapse', run(real, unpainted(20, 56, heights.length - 5)), false],
    ['a capture ending seven frames into a collapse', analyseList(heights.slice(0, COLLAPSE_START + 7), triggers.slice(0, 2)), false],
    ['a collapse easing into the bar as at 144 Hz, 62 59 58 57 56: no stall', analyseList(eased), true, (r) => r.transitions[1].stalls === 0 && r.transitions[3].stalls === 0],
    ['a collapse jittering between 213 and 212 px for ten frames', analyseList(inserted(COLLAPSE_START + 7, Array.from({ length: 9 }, (_, i) => (i % 2 ? 213 : 212)))), false],
    ['one green pixel in both columns on the last row checked', run(real, (f, y) => (f === EXPANDING && y === heights[f] - 4 ? [0, 163, 0] : undefined)), false],
    ['the same flat band in the backdrop colour', run(real, (f, y) => (f === EXPANDING && y >= heights[f] - 60 && y < heights[f] - 1 ? [0, 200, 0] : undefined)), false],
  ]
  let failures = 0
  for (const [name, result, valid, check = () => true] of cases) {
    const ok = (result.problems.length === 0) === valid && (!valid || (result.transitions.length === triggers.length && check(result)))
    if (!ok) failures++
    console.log(`${ok ? 'ok  ' : 'FAIL'} ${name}: ${valid ? 'valid' : 'refused'}${result.problems.length ? ` (${result.problems.join('; ')})` : ''}`)
  }
  if (failures > 0) process.exitCode = 1
}

const columnAt = (x) => {
  const raw = spawnSync(FFMPEG, ['-hide_banner', '-loglevel', 'error', '-i', video, '-fps_mode', 'passthrough', '-vf', `crop=1:${rows}:${x}:${topY}`, '-f', 'rawvideo', '-pix_fmt', 'rgb24', '-'], { maxBuffer: 1 << 30 })
  if (raw.status !== 0) throw new Error(String(raw.stderr))
  return raw.stdout
}
const topY = client.top - region.y
const rows = region.h - topY
const leftColumn = columnAt(client.left + px(5) - region.x)
const rightColumn = columnAt(client.left + client.width - 1 - px(5) - region.x)
const frameCount = leftColumn.length / (rows * 3)
const probe = spawnSync(FFMPEG.replace(/ffmpeg(\.exe)?$/i, 'ffprobe$1'), ['-v', 'error', '-select_streams', 'v:0', '-show_entries', 'frame=pts_time', '-of', 'csv=p=0', video], { encoding: 'utf8', maxBuffer: 1 << 26 })
const times = probe.stdout.trim().split(/\r?\n/).map((line) => Number(line) * 1000)
if (times.length !== frameCount) throw new Error(`${times.length} timestamps for ${frameCount} frames`)
const reader = (raw) => (f, y) => {
  const i = (f * rows + y) * 3
  return [raw[i], raw[i + 1], raw[i + 2]]
}
const { barHeight, tallHeight, transitions, problems: frameProblems } = analyse({ rows, frameCount, times, left: reader(leftColumn), right: reader(rightColumn), triggers, px, rate: RATE })
const problems = [...captureProblems, ...frameProblems]
writeFileSync(join(out, 'summary.json'), JSON.stringify({ label, scale, rate: RATE, capacity, shown, region, frameCount, barHeight, tallHeight, problems, transitions, triggers }, null, 2))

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
console.log(`${label}: scale ${scale}, ${frameCount} frames, heights ${barHeight}..${tallHeight} px, window of ${capacity ?? '?'} rows showing ${shown ?? '?'}, ${transitions.length} transitions`)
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
for (const problem of problems) console.log(`INVALID ${problem}`)
console.log(problems.length === 0 ? 'capture valid' : `${problems.length} problems: these figures are not a measurement`)
process.exitCode = problems.length === 0 ? 0 : 1
