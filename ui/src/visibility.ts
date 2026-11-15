// Tells elements inside a scrolling container when they first become visible
// in it, so rows start native icon loads only once they can be seen.

import { createContext } from 'react'

export interface Visibility {
  /** Calls `onVisible` once, when `element` first intersects the root. The result stops watching. */
  watch(element: Element, onVisible: () => void): () => void
}

/**
 * A watcher whose root is set later (from the container's ref callback);
 * elements watched before that wait for it.
 */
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

/** The watcher of the list the component is in; null outside a list. */
export const VisibilityContext = createContext<Visibility | null>(null)
