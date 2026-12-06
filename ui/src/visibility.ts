import { createContext } from 'react'

export interface Visibility {
  watch(element: Element, onVisible: () => void): () => void
}

export function createVisibility(): Visibility & { setRoot(root: Element | null): void } {
  const callbacks = new Map<Element, () => void>()
  let observer: IntersectionObserver | null = null

  const onChange = (records: IntersectionObserverEntry[]) => {
    for (const record of records) {
      if (!record.isIntersecting) continue
      const callback = callbacks.get(record.target)
      if (callback === undefined) continue
      callbacks.delete(record.target)
      observer?.unobserve(record.target)
      callback()
    }
  }

  return {
    setRoot(root) {
      observer?.disconnect()
      observer = null
      if (root === null) return
      observer = new IntersectionObserver(onChange, { root })
      for (const element of callbacks.keys()) observer.observe(element)
    },
    watch(element, onVisible) {
      callbacks.set(element, onVisible)
      observer?.observe(element)
      return () => {
        if (callbacks.get(element) !== onVisible) return
        callbacks.delete(element)
        observer?.unobserve(element)
      }
    },
  }
}

export const VisibilityContext = createContext<Visibility | null>(null)
