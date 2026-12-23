import { useEffect, useRef, useState, useSyncExternalStore } from 'react'
import type { CSSProperties } from 'react'
import { BULBS, LIGHTS_HEIGHT, LIGHTS_WIDTH, WIRE } from '../festive'
import { playLights } from '../lightShow'

const BULB = 'M-2.2 4C-4.6 6.4-3.8 10.8 0 13.6C3.8 10.8 4.6 6.4 2.2 4Z'
const FLAKES = 28
const SNOW_FADE_MS = 200

export function useMediaQuery(query: string): boolean {
  const [subscribe] = useState(() => (changed: () => void) => {
    const list = window.matchMedia(query)
    list.addEventListener('change', changed)
    return () => list.removeEventListener('change', changed)
  })
  return useSyncExternalStore(subscribe, () => window.matchMedia(query).matches)
}

const useStill = () => useMediaQuery('(prefers-reduced-motion: reduce)')

export function Lights({ lit }: { lit: boolean }) {
  const lights = useRef<HTMLDivElement>(null)
  const still = useStill()
  useEffect(() => {
    if (!lit || lights.current === null) return
    return playLights(lights.current, still)
  }, [lit, still])
  return (
    <div
      ref={lights}
      aria-hidden="true"
      data-festive="lights"
      style={{ width: LIGHTS_WIDTH, height: LIGHTS_HEIGHT }}
      className="festive pointer-events-none absolute top-0 right-3"
    >
      <svg width={LIGHTS_WIDTH} height={LIGHTS_HEIGHT} className="absolute top-0 left-0 overflow-visible">
        <path d={WIRE} fill="none" className="festive-wire" strokeWidth={1.2} strokeLinecap="round" />
      </svg>
      {BULBS.map(({ x, y, color, tilt }) => (
        <span key={x} className="bulb" style={{ left: x, top: y, '--bulb': `var(--bulb-${color})` } as CSSProperties}>
          <span className="bulb-swing" style={{ rotate: `${tilt}deg` }}>
            <span className="bulb-glow" />
            <svg viewBox="-5 -1 10 15" className="bulb-glass bulb-unlit">
              <rect x={-2} y={0} width={4} height={4.4} rx={0.8} className="festive-cap" />
              <path d={BULB} className="bulb-colour" />
            </svg>
            <svg viewBox="-5 -1 10 15" className="bulb-glass bulb-lit">
              <path d={BULB} className="bulb-colour" />
              <ellipse cx={-1.3} cy={7} rx={0.8} ry={1.7} fill="#fff" opacity={0.7} />
            </svg>
          </span>
        </span>
      ))}
    </div>
  )
}

const between = (from: number, to: number) => from + Math.random() * (to - from)

function makeFlake(index: number) {
  const crystal = index % 9 === 0
  const near = index % 5 < 2
  const seconds = crystal ? between(4.2, 5.5) : near ? between(2.8, 4) : between(4.5, 7)
  return {
    crystal,
    fall: {
      left: `${((index + between(0.1, 0.9)) / FLAKES) * 100}%`,
      animationDuration: `${seconds}s`,
      animationDelay: `-${between(0, seconds)}s`,
    },
    sway: { animationDuration: `${between(1.4, 2.8)}s`, animationDelay: `-${between(0, 2)}s` },
    size: near ? between(2.6, 3.8) : between(1.4, 2.2),
    opacity: near ? between(0.75, 0.95) : between(0.35, 0.6),
    spin: `${between(5, 9)}s`,
  }
}

function Flakes({ shown }: { shown: boolean }) {
  const [flakes] = useState(() => Array.from({ length: FLAKES }, (_, index) => makeFlake(index)))
  return (
    <div
      aria-hidden="true"
      data-festive="snow"
      className={`festive flakes pointer-events-none absolute inset-0 overflow-hidden ${shown ? '' : 'opacity-0'}`}
    >
      {flakes.map((flake, index) => (
        <span key={index} className="flake" style={flake.fall}>
          <span className="flake-sway" style={flake.sway}>
            {flake.crystal ? (
              <svg width={8} height={8} viewBox="-5 -5 10 10" className="flake-crystal" style={{ animationDuration: flake.spin }}>
                <path d="M0-4V4M-3.5-2L3.5 2M-3.5 2L3.5-2" />
              </svg>
            ) : (
              <span className="flake-dot" style={{ width: flake.size, height: flake.size, opacity: flake.opacity }} />
            )}
          </span>
        </span>
      ))}
    </div>
  )
}

export function Snow({ falling }: { falling: boolean }) {
  const still = useStill()
  const wanted = falling && !still
  const [mounted, setMounted] = useState(wanted)
  if (wanted && !mounted) setMounted(true)
  useEffect(() => {
    if (wanted || !mounted) return
    const timer = window.setTimeout(() => setMounted(false), SNOW_FADE_MS)
    return () => window.clearTimeout(timer)
  }, [wanted, mounted])
  return mounted ? <Flakes shown={wanted} /> : null
}

export function Hat() {
  return (
    <svg
      aria-hidden="true"
      data-festive="hat"
      viewBox="0 0 24 24"
      className="festive pointer-events-none absolute top-4 left-[18px] size-6 overflow-visible"
    >
      <g transform="translate(7.2 3.4) rotate(-28)">
        <path
          d="M5.2 0C4.8-4.8 1.8-8-2.2-8C-6.4-8-9.6-4.6-9.8 0.8L-7.4 1C-7-2-6.2-3.6-5-4.2C-5.3-2.8-5.4-1.4-5.2 0Z"
          className="festive-scarf"
        />
        <rect x={-6.4} y={-1.6} width={12.8} height={3.4} rx={1.7} className="festive-fur" strokeWidth={0.5} />
        <circle cx={-8.6} cy={1.6} r={2.1} className="festive-fur" strokeWidth={0.5} />
      </g>
    </svg>
  )
}

export function Snowman() {
  return (
    <svg
      aria-hidden="true"
      data-festive="snowman"
      width={24}
      height={30}
      viewBox="0 0 24 30"
      className="festive snowman pointer-events-none absolute bottom-0 left-1"
    >
      <path d="M8.2 13.4L3.4 9.6M5 10.9L3.8 12.2M15.8 13.4L20.6 9.8M19.1 11L20.6 12.1" className="festive-twig" strokeWidth={0.9} strokeLinecap="round" />
      <ellipse cx={12} cy={28.6} rx={11} ry={2.2} className="festive-snow" strokeWidth={0.6} />
      <circle cx={12} cy={22} r={6.4} className="festive-snow" strokeWidth={0.6} />
      <circle cx={12} cy={13.8} r={4.7} className="festive-snow" strokeWidth={0.6} />
      <circle cx={12} cy={6.9} r={3.6} className="festive-snow" strokeWidth={0.6} />
      <path d="M8.9 9.6Q12 11.4 15.1 9.6L15.3 10.6Q12 12.4 8.7 10.6Z" className="festive-scarf" />
      <path d="M13.6 10.9L14.6 14.6L15.9 14.2L15 10.5Z" className="festive-scarf" />
      <rect x={8.4} y={3.3} width={7.2} height={1} rx={0.4} className="festive-coal" />
      <rect x={9.7} y={0.4} width={4.6} height={3.2} rx={0.5} className="festive-coal" />
      <circle cx={10.7} cy={6.2} r={0.55} className="festive-coal" />
      <circle cx={13.3} cy={6.2} r={0.55} className="festive-coal" />
      <path d="M12 7.2L15.4 7.8L12 8.3Z" className="festive-carrot" />
      <circle cx={12} cy={13.2} r={0.55} className="festive-coal" />
      <circle cx={12} cy={15.4} r={0.55} className="festive-coal" />
      <circle cx={12} cy={20.4} r={0.6} className="festive-coal" />
    </svg>
  )
}
