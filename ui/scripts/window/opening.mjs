import { spawn, spawnSync } from 'node:child_process'
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { captureRegion, connect, isMatte, MATTE, sleep, startBackdrop, TEST, windowRect } from './lib.mjs'

const [label = 'opening', out = join(TEST, 'opening', label), cyclesText = '6'] = process.argv.slice(2)
const CYCLES = Number(cyclesText)
const QUICK_CYCLES = Number(process.env.OPENING_QUICK ?? 2)
const RESULT_CYCLES = Number(process.env.OPENING_RESULTS ?? 2)
const FFMPEG = process.env.FFMPEG ?? 'ffmpeg'
const RATE = Number(process.env.OPENING_RATE ?? 75)
const COLUMNS = Number(process.env.OPENING_COLUMNS ?? 360)
const MASK_THRESHOLD = Number(process.env.OPENING_MASK ?? 24)
const MATTE_SHARE = 0.99
const QUERY = 'note'
const SETTLE_MS = 900
const TRACE_MS = 400
const SHIFTS = Array.from({ length: 14 }, (_, i) => i - 3)
const FIRST_LIMIT = 0.5
const HOLD = 0.95
const QUICK_FLOOR = 0.6
const QUICK_BACK = 0.9
const QUICK_EMPTY_FRAMES = 2
const INTERRUPTED_CYCLES = Number(process.env.OPENING_INTERRUPTED ?? 2)
const INTERRUPT_MS = 50
const EXPECT = process.env.OPENING_EXPECT ?? 'fade'
if (!['fade', 'report'].includes(EXPECT)) throw new Error(`OPENING_EXPECT is fade or report, not ${EXPECT}`)
if (process.env.OPENING_SELF_TEST) {
  selfTest()
  process.exit(0)
}
mkdirSync(out, { recursive: true })

const video = join(out, 'capture.mkv')
const runFile = join(out, 'run.json')
const { scale, client, region, triggers, flashes, settings, windowAnimations = true, problems: captureProblems = [] } = process.env.OPENING_ANALYZE_ONLY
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
  const rect = windowRect(pid)
  const client = rect.client
  const expanded = await p.eval(`(async () => { await window.__compass.replay([${JSON.stringify(QUERY)}]); await new Promise(r => setTimeout(r, 300)); return innerHeight })()`)
  await p.eval(`window.__compass.replay([''])`)
  await sleep(300)

  const region = captureRegion(rect, Math.round(expanded * scale), scale)
  const backdrop = await startBackdrop(region, rect, pid)
  p.show() // the launcher active again, so that its Acrylic is on
  await sleep(800)

  const ffmpeg = spawn(FFMPEG, ['-hide_banner', '-loglevel', 'error', '-y', '-f', 'lavfi', '-i',
    `ddagrab=output_idx=0:framerate=${RATE}:draw_mouse=0:video_size=${region.w}x${region.h}:offset_x=${region.x}:offset_y=${region.y}`,
    '-t', '300', '-vf', 'hwdownload,format=bgra', '-c:v', 'libx264rgb', '-crf', '0', '-preset', 'ultrafast', video], { stdio: ['pipe', 'ignore', 'pipe'] })
  let errors = ''
  ffmpeg.stderr.on('data', (chunk) => (errors += chunk))
  const captured = new Promise((resolve) => ffmpeg.on('exit', resolve))
  await sleep(1500)

  const flashes = await markClock(p)
  const triggers = []
  const hideWithEscape = async () => {
    await p.key('Escape')
  }
  const hideWithCommand = () => p.eval(`window.__TAURI_INTERNALS__.invoke('hide')`)
  const interruptOpening = async () => {
    await hideWithEscape()
    await sleep(700)
    const openAt = Date.now()
    p.show()
    await sleep(INTERRUPT_MS)
    const hideAt = Date.now()
    await hideWithEscape()
    return { openAt, hideAt }
  }
  const reopen = async (kind, hide, wait) => {
    const started = Date.now()
    const { openAt = null, hideAt = started } = (await hide()) ?? {}
    await sleep(wait)
    const hiddenSeen = wait > 0 ? !(await p.state()).visible : null
    const showAt = Date.now()
    p.show()
    const returned = Date.now()
    await sleep(SETTLE_MS)
    const after = await p.state()
    triggers.push({
      kind,
      gap: showAt - hideAt,
      openAt,
      hideAt,
      showAt,
      returned,
      hiddenSeen,
      visible: after.visible,
      view: after.view,
      text: after.text,
      status: after.status,
      rows: after.rows.length,
    })
  }
  const half = Math.ceil(CYCLES / 2)
  for (let cycle = 0; cycle < half; cycle++) await reopen('normal', hideWithEscape, 700)
  for (let cycle = 0; cycle < INTERRUPTED_CYCLES; cycle++) await reopen('interrupted', interruptOpening, 700)
  for (let cycle = half; cycle < CYCLES; cycle++) await reopen('normal', hideWithEscape, 700)
  for (let cycle = 0; cycle < QUICK_CYCLES; cycle++) await reopen('quick', hideWithEscape, 0)
  if (RESULT_CYCLES > 0) {
    await p.set(QUERY)
    await p.until((s) => s.expanded && s.status === 'ok' && s.rows.length > 0, 'results')
    await sleep(500)
    for (let cycle = 0; cycle < RESULT_CYCLES; cycle++) await reopen('results', hideWithCommand, 700)
    await p.set('')
  }
  await sleep(600)

  ffmpeg.stdin.write('q')
  await captured
  const problems = await backdrop.finish()
  p.close()
  if (!existsSync(video)) throw new Error(`ffmpeg failed: ${errors}`)
  const settings = readAnimationSettings()
  const run = { scale, client, region, triggers, flashes, settings, windowAnimations: settings.minimizing || settings.clientArea, problems }
  writeFileSync(runFile, JSON.stringify(run, null, 2))
  return run
}

function readAnimationSettings() {
  const command =
    `Add-Type -Namespace Opening -Name Spi -MemberDefinition '[DllImport("user32.dll")] public static extern bool SystemParametersInfoW(uint action, uint size, int[] info, uint flags);'; ` +
    `$info = [int[]](8, 1); $area = [int[]](1); ` +
    `if (-not [Opening.Spi]::SystemParametersInfoW(0x48, 8, $info, 0)) { exit 1 }; ` +
    `if (-not [Opening.Spi]::SystemParametersInfoW(0x1042, 0, $area, 0)) { exit 1 }; "$($info[1]) $($area[0])"`
  const read = spawnSync('powershell', ['-NoProfile', '-Command', command], { encoding: 'utf8', windowsHide: true })
  if (read.status !== 0) throw new Error(`cannot read the animation settings: ${read.stderr}`)
  const [minimizing, clientArea] = read.stdout.trim().split(' ').map((v) => v !== '0')
  return { minimizing, clientArea }
}

async function markClock(p) {
  const marks = []
  for (let i = 0; i < 3; i++) {
    const at = Date.now()
    await p.eval(`document.documentElement.style.background = '#ff0000'`)
    marks.push(at)
    await sleep(400)
    await p.eval(`document.documentElement.style.background = ''`)
    await sleep(400)
  }
  return marks
}

const left = client.left - region.x + px(6)
const top = client.top - region.y + px(6)
const width = px(COLUMNS)
const height = px(44)
const raw = spawnSync(FFMPEG, ['-hide_banner', '-loglevel', 'error', '-i', video, '-fps_mode', 'passthrough', '-vf', `crop=${width}:${height}:${left}:${top}`, '-f', 'rawvideo', '-pix_fmt', 'rgb24', '-'], { maxBuffer: 1 << 30 })
if (raw.status !== 0) throw new Error(String(raw.stderr))
const frameBytes = width * height * 3
const frameCount = raw.stdout.length / frameBytes
const probe = spawnSync(FFMPEG.replace(/ffmpeg(\.exe)?$/i, 'ffprobe$1'), ['-v', 'error', '-select_streams', 'v:0', '-show_entries', 'frame=pts_time', '-of', 'csv=p=0', video], { encoding: 'utf8', maxBuffer: 1 << 26 })
const times = probe.stdout.trim().split(/\r?\n/).map((line) => Number(line) * 1000)
if (times.length !== frameCount) throw new Error(`${times.length} timestamps for ${frameCount} frames`)

const luminance = (f) => {
  const lum = new Float32Array(width * height)
  const base = f * frameBytes
  for (let i = 0; i < lum.length; i++) {
    const j = base + i * 3
    lum[i] = 0.2126 * raw.stdout[j] + 0.7152 * raw.stdout[j + 1] + 0.0722 * raw.stdout[j + 2]
  }
  return lum
}
const median = (lum) => {
  const histogram = new Uint32Array(256)
  for (const v of lum) histogram[Math.min(255, Math.round(v))]++
  let seen = 0
  for (let v = 0; v < 256; v++) {
    seen += histogram[v]
    if (seen * 2 >= lum.length) return v
  }
  return 255
}
const difference = (f, g) => {
  let total = 0
  const a = f * frameBytes
  const b = g * frameBytes
  for (let i = 0; i < frameBytes; i++) total += Math.abs(raw.stdout[a + i] - raw.stdout[b + i])
  return total / frameBytes
}
const redness = (f) => {
  let total = 0
  const base = f * frameBytes
  for (let i = 0; i < width * height; i++) total += raw.stdout[base + i * 3] - raw.stdout[base + i * 3 + 1]
  return total / (width * height)
}
const backdropSeen = (f) => matteShare(raw.stdout, f * frameBytes, width * height) >= MATTE_SHARE

const frameAt = (ms) => {
  const f = times.findIndex((t) => t >= ms)
  return f < 0 ? frameCount - 1 : f
}

const clockOffset = (() => {
  const reds = Array.from({ length: frameCount }, (_, f) => redness(f))
  const head = [...reds.slice(0, 60)].sort((a, b) => a - b)
  const rest = head[Math.floor(head.length / 2)]
  const edges = []
  for (let f = 1; f < frameCount && edges.length < flashes.length; f++) if (reds[f] > rest + 40 && reds[f - 1] <= rest + 40) edges.push(f)
  const offsets = edges.map((f, i) => times[f] - flashes[i]).sort((a, b) => a - b)
  return { value: offsets[Math.floor(offsets.length / 2)], found: edges.length, spread: offsets.length ? offsets[offsets.length - 1] - offsets[0] : NaN }
})()
if (clockOffset.found < flashes.length) {
  console.log(`INVALID found ${clockOffset.found} of the ${flashes.length} red flashes that line the clock up with the video (a reddish window under the backdrop tints the Acrylic)`)
  process.exit(1)
}

const contrast = (lum, mid, mask, shift) => {
  let total = 0
  let used = 0
  for (const i of mask) {
    const j = i + shift * width
    if (j < 0 || j >= lum.length) continue
    total += Math.abs(lum[j] - mid)
    used++
  }
  return used === 0 ? 0 : total / used
}
const rowProfile = (lum, mid) => {
  const profile = new Float32Array(height)
  for (let y = 0; y < height; y++) {
    let total = 0
    for (let x = 0; x < width; x++) total += Math.abs(lum[y * width + x] - mid)
    profile[y] = total / width
  }
  return profile
}
const correlation = (a, b, shift) => {
  const pairs = []
  for (let y = 0; y < height; y++) if (y + shift >= 0 && y + shift < height) pairs.push([a[y + shift], b[y]])
  const meanA = pairs.reduce((s, [v]) => s + v, 0) / pairs.length
  const meanB = pairs.reduce((s, [, v]) => s + v, 0) / pairs.length
  let cov = 0
  let varA = 0
  let varB = 0
  for (const [u, v] of pairs) {
    cov += (u - meanA) * (v - meanB)
    varA += (u - meanA) ** 2
    varB += (v - meanB) ** 2
  }
  return varA === 0 || varB === 0 ? -1 : cov / Math.sqrt(varA * varB)
}

function analyse(appearance) {
  const settledFrame = times.findIndex((t, f) => f >= appearance && t >= times[appearance] + 500)
  if (settledFrame < 0) return null
  const rest = luminance(settledFrame)
  const restMid = median(rest)
  const mask = []
  for (let i = 0; i < rest.length; i++) if (Math.abs(rest[i] - restMid) > MASK_THRESHOLD) mask.push(i)
  const restContrast = contrast(rest, restMid, mask, 0)
  const restProfile = rowProfile(rest, restMid)
  const trace = []
  for (let f = appearance; f < frameCount && times[f] <= times[appearance] + TRACE_MS; f++) {
    const lum = luminance(f)
    const mid = median(lum)
    const level = Math.max(...SHIFTS.map((s) => contrast(lum, mid, mask, s))) / restContrast
    const profile = rowProfile(lum, mid)
    let best = 0
    let bestScore = -2
    for (const s of SHIFTS) {
      const score = correlation(profile, restProfile, s)
      if (score > bestScore) {
        bestScore = score
        best = s
      }
    }
    trace.push({ ms: times[f] - times[appearance], level, offset: level > 0.15 ? best : null })
  }
  return { mask: mask.length, restContrast, trace }
}

function judge(trace, kind = 'normal') {
  const minimum = trace.reduce((m, x, i) => (x.level < trace[m].level ? i : m), 0)
  const settled = trace.findIndex((x, i) => i >= (kind === 'quick' ? minimum : 0) && x.level > 0.97 && x.offset === 0)
  const offsets = trace.map((x) => x.offset).filter((o) => o !== null)
  const common = {
    settledFrames: settled,
    settleMs: settled < 0 ? null : trace[settled].ms,
    holds: settled >= 0 && trace.slice(settled).every((x) => x.level >= HOLD),
    overshoot: Math.max(0, -Math.min(0, ...offsets)),
    firstLevel: trace[0].level,
    firstOffset: trace[0].offset,
    lowest: Math.min(...trace.map((x) => x.level)),
  }
  if (kind === 'quick') {
    // Windows cancelling its own fade-out leaves one or two near-empty frames, on main too; a fade would climb back through partial levels.
    const empty = trace.filter((x) => x.level < QUICK_FLOOR).length
    const back = trace.slice(minimum + 1).find((x) => x.level >= QUICK_FLOOR)
    const flash = empty > QUICK_EMPTY_FRAMES || (back !== undefined && back.level < QUICK_BACK)
    return { ...common, flash, fadeSeen: trace[0].level >= QUICK_BACK, startMs: null }
  }
  const blinkedOut = trace.slice(0, minimum).some((x) => x.level > 0.6) && trace[minimum].level < 0.3
  const started = trace.findIndex((x) => x.level > 0.05)
  const fading = trace.filter((x) => x.level > 0.05 && x.level < 0.95).length
  return {
    ...common,
    flash: blinkedOut || trace[0].level > FIRST_LIMIT,
    fadeSeen: fading >= 2 && trace[0].level <= FIRST_LIMIT,
    startMs: started < 0 ? null : trace[started].ms,
  }
}

function exitOf(levels, expected) {
  const peak = levels.reduce((m, v, i) => (v > levels[m] ? i : m), 0)
  const top = levels[peak]
  const declining = levels.slice(peak + 1).filter((v, i) => v > 0.05 && v < 0.9 * top && v < levels[peak + i] - 0.02).length
  const kind = declining >= 3 ? 'native' : declining <= 1 ? 'instant' : 'unclear'
  const interrupted = expected === 'interrupted'
  const shownBefore = interrupted ? top > 0.05 && top < HOLD : top >= QUICK_BACK
  const hiddenAfter = levels.slice(-3).every((v) => v < 0.05)
  const ok = kind === (interrupted ? 'instant' : expected) && shownBefore && hiddenAfter
  const problem = !shownBefore
    ? interrupted ? `no partly faded frame before the hide (at most ${top.toFixed(2)})` : `not shown before the hide (at most ${top.toFixed(2)})`
    : !hiddenAfter ? 'not hidden at the end' : `${kind}(${declining})`
  return { declining, kind, top, ok, problem }
}

function matteShare(bytes, offset, pixels) {
  let matte = 0
  for (let i = 0; i < pixels; i++) if (isMatte(bytes[offset + i * 3], bytes[offset + i * 3 + 1], bytes[offset + i * 3 + 2])) matte++
  return matte / pixels
}

function judgedKind(kind, animations) {
  // Without Windows' fade-out the hide is instant, so a quick reopen fades in from nothing.
  return kind === 'quick' && !animations ? 'normal' : kind
}

function selfTest() {
  const trace = (levels) => levels.map((level, i) => ({ ms: i * 13, level, offset: level > 0.15 ? 0 : null }))
  const accepted = (levels, kind = 'normal', animations = true) => {
    const verdict = judge(trace(levels), judgedKind(kind, animations))
    return !verdict.flash && verdict.fadeSeen && verdict.holds
  }
  const cases = [
    ['a fade from nothing', [0, 0, 0.11, 0.21, 0.4, 0.61, 0.83, 0.96, 1], true],
    ['opaque, then partial', [0.95, 0.4, 0.65, 1], false],
    ['a fade caught one frame in', [0.31, 0.42, 0.53, 0.64, 0.73, 0.85, 0.93, 0.98, 1], true],
    ['the contents at once, the Acrylic settling', [0.62, 0.8, 0.95, 1], false],
    ['an instant show', [1, 1, 1, 1], false],
    ['opaque, then a fade from nothing', [1, 0.1, 0.4, 0.8, 1], false],
    ['a fade stuck faint', [0, 0.1, 0.2, 0.2, 0.2], false],
    ['a fade that does not hold', [0, 0.3, 0.6, 0.9, 1, 0.5, 0.5], false],
    ['quick: back before the fade-out shows', [1, 1, 1, 1, 1, 1], true, 'quick'],
    ['quick: back at once, the Acrylic settling', [0.96, 0.96, 0.75, 0.92, 0.96, 0.97, 0.98], true, 'quick'],
    ['quick: the fade-out cancelled with one empty frame', [0.95, 0.95, 0.87, 0.25, 1.03, 1.07, 1.06, 1], true, 'quick'],
    ['quick: the fade-out cancelled with two empty frames', [0.96, 0.76, 0.33, 0.25, 1.03, 1.07, 1.06], true, 'quick'],
    ['quick: three empty frames', [0.96, 0.3, 0.2, 0.1, 1, 1], false, 'quick'],
    ['quick: a fade from where the fade-out got to', [1, 1, 0.85, 0.8, 0.84, 0.9, 0.95, 0.99, 1, 1], false, 'quick'],
    ['quick: a fade from nothing after the hide', [1, 1, 0, 0.2, 0.55, 0.8, 1, 1], false, 'quick'],
    ['quick: a dip, then a fade from a partial level', [1, 0.72, 0.34, 0.74, 0.9, 1, 1], false, 'quick'],
    ['quick: does not hold', [1, 0.8, 0.9, 1, 0.42, 0.42], false, 'quick'],
    ['quick: not shown before the hide', [0.5, 0.6, 0.8, 1, 1], false, 'quick'],
    ['quick, window animations off: a fade from nothing after the instant hide', [0, 0.2, 0.55, 0.8, 0.93, 0.98, 1, 1, 1], true, 'quick', false],
    ['quick, window animations off: back at once', [1, 1, 1, 1], false, 'quick', false],
  ]
  const exits = [
    ['the native fade-out', [1, 1, 0.84, 0.74, 0.67, 0.59, 0.5, 0.42, 0.24, 0.17, 0.09, 0, 0, 0], 'native', true],
    ['an instant hide', [1, 1, 1, 0, 0, 0], 'instant', true],
    ['an instant hide caught between two frames', [1, 1, 0.5, 0, 0, 0], 'instant', true],
    ['an instant hide during the opening', [0.2, 0.33, 0.45, 0, 0, 0], 'interrupted', true],
    ['an interrupted opening never shown', [0, 0, 0, 0, 0, 0], 'interrupted', false],
    ['an interrupted opening already settled', [1, 1, 1, 0, 0, 0], 'interrupted', false],
    ['an interrupted opening that fades out', [0.4, 0.6, 0.5, 0.4, 0.3, 0.2, 0, 0, 0], 'interrupted', false],
    ['a fade-out that never ends', [1, 0.8, 0.6, 0.5, 0.5, 0.5], 'native', false],
    ['a held level, then a cut', [1, 0.5, 0.5, 0.5, 0, 0, 0], 'native', false],
    ['an instant hide where the native one was due', [1, 1, 0, 0, 0], 'native', false],
  ]
  const references = [
    ['the backdrop alone', () => MATTE, true],
    ['the backdrop with a few stray pixels', (i) => (i === 7 ? [255, 255, 255] : MATTE), true],
    ['a window over the backdrop', () => [0, 0, 0], false],
    ['a third of it covered', (i) => (i < 67 ? [32, 32, 32] : MATTE), false],
  ]
  const crop = (fill) => Buffer.from(Array.from({ length: 200 }, (_, i) => fill(i)).flat())
  let failures = 0
  const report = (ok, text) => {
    if (!ok) failures++
    console.log(`${ok ? 'ok  ' : 'FAIL'} ${text}`)
  }
  for (const [name, levels, expected, kind, animations] of cases) report(accepted(levels, kind, animations) === expected, `${name}: ${expected ? 'accepted' : 'refused'}`)
  for (const [name, levels, expected, ok] of exits) report(exitOf(levels, expected).ok === ok, `${name}: ${ok ? 'accepted' : 'refused'} as ${expected}`)
  for (const [name, fill, ok] of references) report((matteShare(crop(fill), 0, 200) >= MATTE_SHARE) === ok, `hidden reference, ${name}: ${ok ? 'accepted' : 'refused'}`)
  if (failures > 0) process.exit(1)
}

const videoTime = (wall) => wall + clockOffset.value
const hiddenFrame = frameAt(videoTime(triggers.find((t) => t.kind === 'normal').showAt) - 300)
const hiddenSteps = Array.from({ length: frameCount }, (_, f) => difference(f, hiddenFrame))
const runProblems = [...captureProblems]
if (!backdropSeen(hiddenFrame)) runProblems.push(`the backdrop was not seen in the hidden reference frame ${hiddenFrame}, so something covered the bar's place`)
const HIDDEN_LIMIT = 3
const EXIT_MS = 300

function findAppearance(trigger) {
  if (judgedKind(trigger.kind, windowAnimations) === 'quick') return frameAt(videoTime(trigger.hideAt) - 40)
  const showVideo = videoTime(trigger.showAt)
  const from = frameAt(showVideo - 60)
  const until = frameAt(showVideo + 250)
  for (let f = Math.max(1, from); f <= until; f++) {
    if (hiddenSteps[f] >= HIDDEN_LIMIT && hiddenSteps[f - 1] < HIDDEN_LIMIT) return f
  }
  return undefined
}

function exitLevels(trigger) {
  const hidden = frameAt(videoTime(trigger.showAt) - 60)
  const shown = difference(frameAt(videoTime(trigger.showAt) + SETTLE_MS - 100), hidden)
  const levels = []
  for (let f = frameAt(videoTime(trigger.hideAt) - 40); f < frameCount && times[f] <= videoTime(trigger.hideAt) + EXIT_MS; f++) levels.push(difference(f, hidden) / shown)
  return levels
}

const expectedExit = (kind) => (kind === 'interrupted' ? 'interrupted' : windowAnimations ? 'native' : 'instant')

const shows = triggers.map((trigger) => {
  const showVideo = videoTime(trigger.showAt)
  const levels = trigger.kind === 'quick' ? null : exitLevels(trigger)
  const expected = expectedExit(trigger.kind)
  const exit = levels && { ...exitOf(levels, expected), expected, levels: levels.map((v) => v.toFixed(2)).join(' ') }
  const referenceSeen = trigger.kind === 'quick' ? null : backdropSeen(frameAt(showVideo - 60))
  const appearance = findAppearance(trigger)
  if (appearance === undefined) return { ...trigger, exit, referenceSeen, missing: true }
  const result = analyse(appearance)
  if (result === null) return { ...trigger, exit, referenceSeen, appearance, missing: true }
  const verdict = judge(result.trace, judgedKind(trigger.kind, windowAnimations))
  return {
    ...trigger,
    exit,
    referenceSeen,
    appearance,
    showToAppearanceMs: times[appearance] - showVideo,
    mask: result.mask,
    ...verdict,
    trace: result.trace.map((x) => `${x.ms.toFixed(0)}ms:${x.level.toFixed(2)}/${x.offset ?? '-'}`).join(' '),
  }
})
writeFileSync(join(out, 'summary.json'), JSON.stringify({ label, scale, rate: RATE, region, frameCount, clockOffset, problems: runProblems, shows }, null, 2))

const first = shows.find((s) => s.kind === 'normal' && s.appearance !== undefined)
if (first) {
  const start = Math.max(0, first.appearance - 1)
  const cropWidth = px(COLUMNS + 20)
  const cropHeight = px(56 + 20)
  spawnSync(FFMPEG, ['-hide_banner', '-loglevel', 'error', '-y', '-i', video, '-vf',
    `select='between(n\\,${start}\\,${start + 15})',crop=${cropWidth}:${cropHeight}:${client.left - region.x - px(10)}:${client.top - region.y - px(10)},tile=4x4:padding=6:color=white`,
    '-frames:v', '1', '-update', '1', join(out, 'opening-frames.png')])
}
spawnSync(FFMPEG, ['-hide_banner', '-loglevel', 'error', '-y', '-i', video, '-c:v', 'libx264', '-pix_fmt', 'yuv420p', '-crf', '16', join(out, 'capture.mp4')])
spawnSync(FFMPEG, ['-hide_banner', '-loglevel', 'error', '-y', '-i', video, '-vf', 'setpts=10*PTS', '-r', '30', '-c:v', 'libx264', '-pix_fmt', 'yuv420p', '-crf', '16', join(out, 'capture-slow.mp4')])

const mean = (values) => (values.length ? values.reduce((a, b) => a + b, 0) / values.length : NaN)
const max = (values) => (values.length ? Math.max(...values) : NaN)
console.log(`${label}: scale ${scale}, ${frameCount} frames at ${RATE} fps, ${shows.filter((s) => !s.missing).length} appearances found for ${triggers.length} shows, clock offset from ${clockOffset.found} marks (spread ${clockOffset.spread.toFixed(0)} ms)`)
console.log('hide stand-in: Escape on an empty query (Rust hide_window, as a focus loss); results cycles hide with the page command `hide`')
console.log(
  `window animations ${windowAnimations ? 'on' : 'off'} (${JSON.stringify(settings ?? 'not recorded')}): a hide after the opening expects ${expectedExit('normal')}, an interrupted opening instant` +
    (windowAnimations ? '' : ', a quick reopen a fade from nothing'),
)
for (const kind of ['normal', 'interrupted', 'quick', 'results']) {
  const list = shows.filter((s) => s.kind === kind)
  if (list.length === 0) continue
  const good = list.filter((s) => !s.missing)
  const settled = good.filter((s) => s.settleMs !== null)
  const exits = list.filter((s) => s.exit !== null).map((s) => s.exit.problem)
  console.log(
    `  ${kind.padEnd(11)} n=${good.length}/${list.length} flashes ${good.filter((s) => s.flash).length}, held ${good.filter((s) => s.holds).length}` +
      (judgedKind(kind, windowAnimations) === 'quick'
        ? `, lowest ${Math.min(...good.map((s) => s.lowest)).toFixed(2)}, gap ${list.map((s) => s.gap).join('/')} ms`
        : `, fade starts ${mean(good.map((s) => s.startMs).filter((v) => v !== null)).toFixed(0)} ms after appearing, show to appearance ${mean(good.map((s) => s.showToAppearanceMs)).toFixed(0)} ms, first-frame level ${mean(good.map((s) => s.firstLevel)).toFixed(2)}`) +
      `, settle ${mean(settled.map((s) => s.settleMs)).toFixed(0)} ms (max ${max(settled.map((s) => s.settleMs)).toFixed(0)}, unsettled ${good.length - settled.length})` +
      `, overshoot max ${max(good.map((s) => s.overshoot))} px` +
      (exits.length ? `, exits ${exits.join(' ')}` : ''),
  )
}
let refused = 0
for (const [i, s] of shows.entries()) {
  const problems = []
  if (s.missing) problems.push('MISSING: no appearance found')
  else {
    const quick = judgedKind(s.kind, windowAnimations) === 'quick'
    if (s.flash) problems.push(quick ? 'BLINK' : 'FLASH')
    if (!s.fadeSeen) problems.push(quick ? 'NOT SHOWN BEFORE THE HIDE' : 'NO FADE')
    if (!s.holds) problems.push('NOT HELD')
  }
  if (s.exit && !s.exit.ok) problems.push(`EXIT ${s.exit.problem}, expected ${s.exit.expected}`)
  if (s.hiddenSeen === false || !s.visible) problems.push(`STATE hiddenSeen ${s.hiddenSeen}, visible ${s.visible}`)
  if (s.referenceSeen === false) problems.push('BACKDROP not seen in the hidden frame the exit is measured against')
  if (problems.length === 0) continue
  refused++
  console.log(`${problems.join(', ')} show ${i} (${s.kind}): ${s.trace ?? ''}`)
}
const results = shows.filter((s) => s.kind === 'results')
if (results.length) console.log(`results reopen state: ${results.map((s) => `${s.view}/${JSON.stringify(s.text)}/${s.status}/${s.rows} rows`).join(', ')}`)
for (const problem of runProblems) console.log(`INVALID ${problem}`)
if (EXPECT === 'fade') {
  const passed = refused === 0 && shows.length > 0 && runProblems.length === 0
  console.log(passed ? 'ALL PASSED' : `${refused} of ${shows.length} shows FAILED${runProblems.length ? `, ${runProblems.length} problems with the capture` : ''}`)
  process.exitCode = passed ? 0 : 1
} else {
  console.log(`report only: ${refused} of ${shows.length} shows would fail the fade check`)
  process.exitCode = runProblems.length === 0 ? 0 : 1
}
