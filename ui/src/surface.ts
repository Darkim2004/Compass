import type { Surface } from './types'

export const DURATION_MS = 150
// How long after it is applied a height is taken for painted. Animation frames run ahead of the
// screen: with two of them between, KWin's blur came out up to 40 ms before the page.
export const PAINT_MS = 100

export interface Cut {
  side: number
  top: number
  visible: number
  layout: number
}

export interface Port {
  frame: (run: (now: number) => void) => number
  cancel: (id: number) => void
  show: (cut: Cut | null) => void
  report: (serial: number, sequence: number, height: number) => void
  reducedMotion: () => boolean
}

// cubic-bezier(0.2, 0, 0, 1), as the window of Windows moves.
export function ease(t: number): number {
  const at = (s: number, first: number, second: number) =>
    3 * (1 - s) ** 2 * s * first + 3 * (1 - s) * s ** 2 * second + s ** 3
  let low = 0
  let high = 1
  for (let step = 0; step < 30; step += 1) {
    const middle = (low + high) / 2
    if (at(middle, 0.2, 0) < t) low = middle
    else high = middle
  }
  return at((low + high) / 2, 0, 1)
}

export function surfaceDriver(port: Port): (next: Surface) => void {
  let visible: number | null = null
  let pending: number | null = null

  return ({ tall, side, top, height: to, animate, serial }) => {
    if (pending !== null) port.cancel(pending)
    pending = null
    if (!tall) {
      visible = null
      port.show(null)
      return
    }
    const from = animate && visible !== null && !port.reducedMotion() ? visible : to
    // Laid out once, at the taller of the two heights.
    const layout = Math.max(from, to)
    // What was applied and not yet reported, the first with the time of the first frame.
    const applied: { at: number | null; height: number }[] = [{ at: null, height: from }]
    let reported: number | null = null
    let start: number | null = null
    let sequence = 0
    visible = from
    port.show({ side, top, visible: from, layout })

    const step = (now: number) => {
      start ??= now
      const t = from === to ? 1 : Math.min(1, (now - start) / DURATION_MS)
      const height = t < 1 ? from + (to - from) * ease(t) : to
      visible = height
      port.show({ side, top, visible: height, layout: t < 1 ? layout : to })
      applied[0].at ??= now
      if (applied.at(-1)!.height !== height) applied.push({ at: now, height })
      let painted: number | null = null
      while (applied.length > 0 && now - applied[0].at! >= PAINT_MS) painted = applied.shift()!.height
      if (painted !== null) {
        reported = painted
        sequence += 1
        port.report(serial, sequence, painted)
      }
      pending = t < 1 || reported !== to ? port.frame(step) : null
    }
    pending = port.frame(step)
  }
}
