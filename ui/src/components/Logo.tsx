import { useEffect, useRef, useSyncExternalStore } from 'react'
import compassIcon from '../assets/compass.svg?raw'
import { createNeedle, HOMING_MS } from '../needle.ts'
import type { Needle } from '../needle.ts'

const reduced = window.matchMedia('(prefers-reduced-motion: reduce)')

function onReducedChange(listener: () => void): () => void {
  reduced.addEventListener('change', listener)
  return () => reduced.removeEventListener('change', listener)
}

function needleOf(mark: HTMLElement): Needle {
  const drawn = mark.querySelector<SVGGElement>('.compass-needle')
  return createNeedle({
    turn: (degrees, ms) => {
      if (drawn === null) return
      drawn.style.transitionDuration = `${Math.round(ms)}ms`
      drawn.style.rotate = `${degrees}deg`
    },
    later: (run, ms) => {
      const timer = window.setTimeout(run, ms)
      return () => window.clearTimeout(timer)
    },
    random: Math.random,
  })
}

export function Logo({ seeking, visible }: { seeking: boolean; visible: boolean }) {
  const mark = useRef<HTMLSpanElement>(null)
  const needle = useRef<Needle | null>(null)
  const still = useSyncExternalStore(onReducedChange, () => reduced.matches) || !visible
  useEffect(() => {
    if (mark.current === null) return
    needle.current ??= needleOf(mark.current)
    if (seeking && !still) needle.current.seek()
    else needle.current.rest(still ? 0 : HOMING_MS)
  }, [seeking, still])
  useEffect(() => () => needle.current?.rest(0), [])
  return (
    <span
      ref={mark}
      aria-hidden="true"
      data-logo=""
      className="pointer-events-none absolute top-4 left-[18px] size-6 text-muted [&>svg]:size-full"
      dangerouslySetInnerHTML={{ __html: compassIcon }}
    />
  )
}

export function LogoPlace() {
  return <span aria-hidden="true" className="size-6 shrink-0" />
}
