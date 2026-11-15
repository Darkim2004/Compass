// Background loads of the shell icons the Rust `icon://` scheme serves. A URL
// is fetched at most once: loaded ones show at once on later renders, failed
// ones are not retried (the row keeps its theme SVG).

const loaded = new Set<string>()
const failed = new Set<string>()
const loading = new Map<string, Promise<boolean>>()

export function isLoaded(url: string): boolean {
  return loaded.has(url)
}

export function hasFailed(url: string): boolean {
  return failed.has(url)
}

/** Resolves to whether the image loaded; never rejects. */
export function load(url: string): Promise<boolean> {
  if (loaded.has(url)) return Promise.resolve(true)
  if (failed.has(url)) return Promise.resolve(false)
  const running = loading.get(url)
  if (running !== undefined) return running

  const promise = new Promise<boolean>((resolve) => {
    const image = new Image()
    image.decoding = 'async'
    image.onload = () => {
      loading.delete(url)
      loaded.add(url)
      resolve(true)
    }
    image.onerror = () => {
      loading.delete(url)
      failed.add(url)
      resolve(false)
    }
    image.src = url
  })
  loading.set(url, promise)
  return promise
}

/** The pixel size asked of the shell for a 20 px icon. */
export function shellIconPixels(): number {
  return Math.round(20 * Math.max(2, window.devicePixelRatio || 1))
}
