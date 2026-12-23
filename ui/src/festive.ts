export const LIGHTS_WIDTH = 264
export const LIGHTS_HEIGHT = 30
const SWAGS = 3
const DIP = 9
const ALONG = [0.14, 0.38, 0.62, 0.86]
const COLORS = ['red', 'gold', 'green', 'blue'] as const

const SPAN = LIGHTS_WIDTH / SWAGS
const STARTS = Array.from({ length: SWAGS }, (_, swag) => swag * SPAN)

export const WIRE = STARTS.map((start) => `M${start} -0.5Q${start + SPAN / 2} ${DIP} ${start + SPAN} -0.5`).join('')

export const BULBS = STARTS.flatMap((start) =>
  ALONG.map((t) => ({ x: start + t * SPAN, y: 2 * t * (1 - t) * DIP - 0.5 })),
).map((place, index) => ({
  ...place,
  color: COLORS[index % COLORS.length],
  tilt: (index % 2 ? 1 : -1) * (6 + (index % 3) * 4),
}))

export interface Pattern {
  step: number
  fade: number
  level: (index: number, tick: number) => number
}

const DIM = 0.1

export const CYCLE: readonly Pattern[] = [
  {
    step: 380,
    fade: 380,
    level: (index, tick) => DIM + (1 - DIM) * Math.max(0, Math.cos(((index - tick * 0.45) * Math.PI) / 4)) ** 2,
  },
  { step: 800, fade: 450, level: (index, tick) => ((index + 2 * tick) % 3 === 0 ? 1 : DIM) },
  { step: 1800, fade: 800, level: (index, tick) => ((index + tick) % 2 ? 1 : DIM) },
  { step: 1100, fade: 800, level: () => (Math.random() < 0.2 ? DIM : 1) },
]

export const PATTERN_MS = 14000

export interface Swing {
  angle: number
  speed: number
  heat: number
}

const STIFFNESS = 110
const DAMPING = 2.4
const COOLING = 1.4
const TOP_SPEED = 320

export function push(bulb: Swing, speed: number, heat: number): void {
  bulb.speed = Math.max(-TOP_SPEED, Math.min(TOP_SPEED, bulb.speed + speed))
  bulb.heat = Math.max(bulb.heat, heat)
}

export function advance(bulb: Swing, seconds: number): boolean {
  bulb.speed += (-STIFFNESS * bulb.angle - DAMPING * bulb.speed) * seconds
  bulb.angle += bulb.speed * seconds
  bulb.heat = Math.max(0, bulb.heat - COOLING * seconds)
  if (Math.abs(bulb.angle) > 0.2 || Math.abs(bulb.speed) > 2) return true
  bulb.angle = 0
  bulb.speed = 0
  return bulb.heat > 0
}
