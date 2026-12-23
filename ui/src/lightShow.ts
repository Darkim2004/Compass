import { advance, BULBS, CYCLE, PATTERN_MS, push } from './festive'
import type { Swing } from './festive'

const FIRST_MS = 150
const EACH_MS = 45
const SETTLE_MS = 500
const COME_ON_FADE_MS = 200
const FLARE_FADE_MS = 80
const REACH = 13
const BELOW_WIRE = 8
const NEIGHBOURS = [
  { away: 1, share: 0.55 },
  { away: 2, share: 0.28 },
]
const RIPPLE_MS = 70

interface Bulb extends Swing {
  x: number
  y: number
  tilt: number
  level: number
  fade: number
  swinging: HTMLElement
  glow: HTMLElement
  glass: SVGElement
}

function paint(bulb: Bulb): void {
  const level = Math.max(bulb.level, bulb.heat)
  const fade = `${bulb.heat > 0 ? FLARE_FADE_MS : bulb.fade}ms`
  bulb.glass.style.transitionDuration = fade
  bulb.glow.style.transitionDuration = fade
  bulb.glass.style.opacity = String(level)
  bulb.glow.style.opacity = `calc(${level} * var(--bulb-glow))`
  bulb.glow.style.scale = String(1 + bulb.heat * 0.6)
  bulb.swinging.style.rotate = `${bulb.tilt + bulb.angle}deg`
}

function read(lights: HTMLElement): Bulb[] {
  return [...lights.querySelectorAll<HTMLElement>('.bulb')].map((element, index) => ({
    ...BULBS[index],
    level: 0,
    fade: COME_ON_FADE_MS,
    angle: 0,
    speed: 0,
    heat: 0,
    swinging: element.querySelector<HTMLElement>('.bulb-swing')!,
    glow: element.querySelector<HTMLElement>('.bulb-glow')!,
    glass: element.querySelector<SVGElement>('.bulb-lit')!,
  }))
}

export function playLights(lights: HTMLElement, still: boolean): () => void {
  const bulbs = read(lights)
  const show = (level: number) => {
    for (const bulb of bulbs) {
      Object.assign(bulb, { level, angle: 0, speed: 0, heat: 0 })
      paint(bulb)
    }
  }
  if (still) {
    show(1)
    return () => show(0)
  }
  show(0)

  const timers = new Set<number>()
  const later = (ms: number, run: () => void) => {
    const timer = window.setTimeout(() => {
      timers.delete(timer)
      run()
    }, ms)
    timers.add(timer)
  }

  let playing = 0
  let tick = 0
  let spent = 0
  const beat = () => {
    const pattern = CYCLE[playing]
    bulbs.forEach((bulb, index) => {
      bulb.level = pattern.level(index, tick)
      bulb.fade = pattern.fade
      paint(bulb)
    })
    tick += 1
    spent += pattern.step
    if (spent >= PATTERN_MS) {
      spent = 0
      playing = (playing + 1) % CYCLE.length
    }
    later(pattern.step, beat)
  }
  bulbs.forEach((bulb, index) => {
    later(FIRST_MS + index * EACH_MS, () => {
      bulb.level = 1
      paint(bulb)
    })
  })
  later(FIRST_MS + bulbs.length * EACH_MS + SETTLE_MS, beat)

  let frame = 0
  let last = 0
  const swing = (now: number) => {
    const seconds = Math.min(0.032, (now - last) / 1000)
    last = now
    let moving = false
    for (const bulb of bulbs) {
      moving = advance(bulb, seconds) || moving
      paint(bulb)
    }
    frame = moving ? requestAnimationFrame(swing) : 0
  }
  const nudge = (index: number, speed: number, heat: number) => {
    const bulb = bulbs[index]
    if (bulb === undefined) return
    push(bulb, speed, heat)
    if (frame !== 0) return
    last = performance.now()
    frame = requestAnimationFrame(swing)
  }

  let previous: number | null = null
  const onMove = (event: PointerEvent) => {
    const box = lights.getBoundingClientRect()
    const x = event.clientX - box.left
    const y = event.clientY - box.top
    const moved = previous === null ? 0 : x - previous
    previous = x
    bulbs.forEach((bulb, index) => {
      if (Math.hypot(x - bulb.x, y - bulb.y - BELOW_WIRE) > REACH) return
      const speed = -(moved || 2) * 22
      const fresh = bulb.heat < 0.6
      nudge(index, speed, 1)
      if (!fresh) return
      for (const { away, share } of NEIGHBOURS) {
        later(away * RIPPLE_MS, () => {
          nudge(index - away, speed * share, share)
          nudge(index + away, speed * share, share)
        })
      }
    })
  }
  const onLeave = () => {
    previous = null
  }
  window.addEventListener('pointermove', onMove)
  document.documentElement.addEventListener('pointerleave', onLeave)

  return () => {
    timers.forEach(window.clearTimeout)
    cancelAnimationFrame(frame)
    window.removeEventListener('pointermove', onMove)
    document.documentElement.removeEventListener('pointerleave', onLeave)
    show(0)
  }
}
