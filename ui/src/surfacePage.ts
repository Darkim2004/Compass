import type { Port } from './surface'

const LENGTHS = ['side', 'top', 'visible', 'layout'] as const

export function surfacePort(
  report: Port['report'],
  root: HTMLElement = document.documentElement,
  reduced: { matches: boolean } = window.matchMedia('(prefers-reduced-motion: reduce)'),
): Port {
  return {
    frame: (run) => window.requestAnimationFrame(run),
    cancel: (id) => window.cancelAnimationFrame(id),
    show: (cut) => {
      root.classList.toggle('tall', cut !== null)
      for (const length of LENGTHS) {
        if (cut === null) root.style.removeProperty(`--${length}`)
        else root.style.setProperty(`--${length}`, `${cut[length]}px`)
      }
    },
    report,
    reducedMotion: () => reduced.matches,
  }
}
