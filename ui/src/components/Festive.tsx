import { useEffect, useState } from 'react'
import type { CSSProperties } from 'react'

const LIGHTS_MS = 700
const LIGHTS_WIDTH = 194
const LIGHTS_HEIGHT = 18
const ANCHORS = [4, 66, 128, 190]
const SAG = 12
const ALONG = [0.25, 0.5, 0.75]
const COLORS = ['red', 'gold', 'green', 'blue'] as const

const SWAGS = ANCHORS.slice(1).map((end, index) => {
  const start = ANCHORS[index]
  return { start, end, d: `M${start} 0Q${(start + end) / 2} ${SAG} ${end} 0` }
})

const BULBS = SWAGS.flatMap(({ start, end }) =>
  ALONG.map((t) => ({ x: start + t * (end - start), y: 2 * t * (1 - t) * SAG })),
).map((bulb, index) => ({ ...bulb, color: COLORS[index % COLORS.length] }))

const BAR_DRIFT =
  'M0 8L0 5.5Q9.15 -1.48 18.31 6Q29.11 -0.24 39.92 5.65Q51.66 -0.38 63.4 5.34Q76.81 0.05 90.22 5.51Q105.78 2.92 121.35 5.88Q136.05 -0.03 150.76 6.32Q165.28 1.46 179.8 5.11Q195.29 3.69 210.78 5.68Q227.18 0.03 243.57 5.5Q257.26 -1.42 270.94 5.13Q283.02 2.32 295.09 5.23Q306.85 3.5 318.61 5.98Q331.13 2.58 343.65 5.09Q357.17 -0.24 370.7 5.17Q380.31 2.72 389.93 5.62Q403.07 1.76 416.22 6.13Q432.51 4.13 448.79 5.89Q460.64 0.18 472.5 5.11Q485.69 3.42 498.89 5.83Q510.26 2.13 521.64 5.81Q533.41 1.04 545.17 5.54Q556.15 -1.38 567.14 5.76Q583.06 0.37 598.99 5.51Q612.19 1.22 625.4 5.44Q641.92 1.92 658.45 5.41Q669.22 0.69 680 5.91L680 8Z'
const FOOTER_DRIFT =
  'M0 6L0 3.5Q7.93 0.8 15.87 3.96Q24.11 -0.76 32.35 3.83Q43.8 0.72 55.25 3.74Q65.1 1.66 74.95 3.4Q83.84 1.05 92.73 3.58Q106.28 1.04 119.84 4.28Q129.25 -0.29 138.66 3.57Q150.37 0.68 162.07 4.07Q172.1 -0.52 182.13 4.38Q191.37 0.31 200.62 3.4Q208.64 1.04 216.67 3.16Q228.15 2.12 239.64 3.55Q254.09 1.28 268.55 3.14Q276.61 -0.22 284.67 3.27Q299.06 1.41 313.44 4.17Q326.81 -1.09 340.18 3.38Q354.92 -0.54 369.65 3.8Q379.32 0.16 388.98 4.37Q403.39 -0.65 417.8 3.91Q431.67 2.49 445.55 3.47Q459.95 0.41 474.36 3.45Q485.75 -0.73 497.15 3.79Q511.39 -1.28 525.63 3.8Q539.08 0.57 552.53 4.08Q560.79 2.29 569.05 3.24Q577.72 1.16 586.4 3.63Q596.89 0.7 607.39 4.25Q617.9 1.83 628.41 3.6Q640.09 -1.01 651.76 4.26Q665.88 -1.27 680 3.32L680 6Z'
const LOGO_CAP =
  'M2.7 8.61L0.91 7.96Q0.08 4.65 3.42 3.9Q2.94 -0.94 7.33 1.17Q9.01 -2.49 12 0.2Q15.32 -4.06 16.67 1.17Q20.72 -0.45 20.58 3.9Q24.09 4.55 23.09 7.96L21.3 8.61A9.9 9.9 0 0 0 2.7 8.61Z'

export function Lights({ lit }: { lit: boolean }) {
  const [play, setPlay] = useState(true)
  useEffect(() => {
    const timer = window.setTimeout(() => setPlay(false), LIGHTS_MS)
    return () => window.clearTimeout(timer)
  }, [])
  return (
    <svg
      aria-hidden="true"
      data-festive="lights"
      data-play={play ? '' : undefined}
      data-off={lit ? undefined : ''}
      width={LIGHTS_WIDTH}
      height={LIGHTS_HEIGHT}
      viewBox={`0 0 ${LIGHTS_WIDTH} ${LIGHTS_HEIGHT}`}
      className="festive-lights pointer-events-none absolute top-0 right-2.5 overflow-visible"
    >
      <defs>
        {COLORS.map((color) => (
          <radialGradient key={color} id={`festive-glow-${color}`}>
            <stop offset="0" style={{ stopColor: `var(--bulb-${color})`, stopOpacity: 0.55 }} />
            <stop offset="1" style={{ stopColor: `var(--bulb-${color})`, stopOpacity: 0 }} />
          </radialGradient>
        ))}
      </defs>
      {SWAGS.map(({ d }) => (
        <path key={d} d={d} fill="none" className="festive-wire" strokeWidth={1} strokeLinecap="round" />
      ))}
      {BULBS.map(({ x, y, color }, index) => (
        <g key={x} transform={`translate(${x} ${y})`} style={{ '--i': index } as CSSProperties}>
          <circle className="bulb-glow" cy={4.8} r={4.6} fill={`url(#festive-glow-${color})`} />
          <rect className="festive-cap" x={-1.2} y={-0.4} width={2.4} height={2} rx={0.5} />
          <ellipse className="bulb-glass" cy={4.8} rx={2.2} ry={3.1} style={{ fill: `var(--bulb-${color})` }} />
        </g>
      ))}
    </svg>
  )
}

export function LogoSnow() {
  return (
    <svg
      aria-hidden="true"
      data-festive="logo"
      viewBox="0 0 24 24"
      className="festive pointer-events-none absolute top-4 left-[18px] size-6 overflow-visible"
    >
      <path d={LOGO_CAP} className="festive-snow" strokeWidth={0.6} />
    </svg>
  )
}

function Drift({ d, height, name, className = '' }: { d: string; height: number; name: string; className?: string }) {
  return (
    <svg
      aria-hidden="true"
      data-festive={name}
      viewBox={`0 0 680 ${height}`}
      preserveAspectRatio="none"
      style={{ height }}
      className={`festive pointer-events-none absolute bottom-0 left-0 w-full ${className}`}
    >
      <path d={d} className="festive-snow" strokeWidth={0.75} vectorEffect="non-scaling-stroke" />
    </svg>
  )
}

export function BarSnow({ shown }: { shown: boolean }) {
  return <Drift d={BAR_DRIFT} height={8} name="bar-snow" className={`bar-snow ${shown ? '' : 'opacity-0'}`} />
}

export function FooterSnow() {
  return <Drift d={FOOTER_DRIFT} height={6} name="footer-snow" />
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
