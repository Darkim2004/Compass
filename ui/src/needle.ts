export interface Dial {
  readonly turn: (degrees: number, ms: number) => void
  readonly later: (run: () => void, ms: number) => () => void
  readonly random: () => number
}

export interface Needle {
  readonly seek: () => void
  readonly rest: (ms: number) => void
}

export const HOMING_MS = 700

export function createNeedle(dial: Dial): Needle {
  let angle = 0
  let cancel: (() => void) | null = null
  const between = (low: number, high: number) => low + dial.random() * (high - low)
  const wander = () => {
    angle += (dial.random() < 0.5 ? -1 : 1) * between(50, 420)
    const ms = between(600, 2200)
    dial.turn(angle, ms)
    const pause = dial.random() < 0.35 ? between(120, 600) : 0
    cancel = dial.later(wander, ms + pause)
  }
  return {
    seek: () => {
      if (cancel === null) wander()
    },
    rest: (ms) => {
      cancel?.()
      cancel = null
      angle = Math.round(angle / 360) * 360
      dial.turn(angle, ms)
    },
  }
}
