import type { Port } from './surface'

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
      if (cut === null) {
        root.style.removeProperty('--visible')
        root.style.removeProperty('--layout')
        return
      }
      root.style.setProperty('--visible', `${cut.visible}px`)
      root.style.setProperty('--layout', `${cut.layout}px`)
    },
    report,
    reducedMotion: () => reduced.matches,
  }
}
