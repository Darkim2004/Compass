import { useEffect, useRef, useState } from 'react'
import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { SearchBar } from './components/SearchBar'

interface Appearance {
  theme: 'light' | 'dark' | null
  backdrop: boolean
}

let warned = false
// Outside Tauri (plain `npm run dev` in a browser) every call fails; say so once.
function warnOnce(error: unknown) {
  if (!warned) {
    warned = true
    console.warn('Tauri is unavailable; running without the host.', error)
  }
}

function applyAppearance({ theme, backdrop }: Appearance) {
  const root = document.documentElement
  if (theme) root.dataset.theme = theme
  else delete root.dataset.theme
  root.classList.toggle('no-backdrop', !backdrop)
}

export default function App() {
  const [query, setQuery] = useState('')
  const input = useRef<HTMLInputElement>(null)
  const queryRef = useRef(query)
  queryRef.current = query

  useEffect(() => {
    let disposed = false
    const unlisten: Array<() => void> = []
    // listen() resolves asynchronously; if we were unmounted meanwhile, detach at once.
    const track = (off: () => void) => (disposed ? off() : unlisten.push(off))

    try {
      listen('compass://shown', () => {
        input.current?.focus()
        input.current?.select()
      })
        .then(track)
        .catch(warnOnce)

      listen<Appearance>('compass://appearance', (e) => applyAppearance(e.payload))
        .then(track)
        .catch(warnOnce)

      // The event may have fired before the listener existed.
      invoke<Appearance>('appearance').then(applyAppearance).catch(warnOnce)
    } catch (error) {
      warnOnce(error)
    }

    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return
      e.preventDefault()
      if (queryRef.current) {
        setQuery('')
      } else {
        try {
          invoke('hide').catch(warnOnce)
        } catch (error) {
          warnOnce(error)
        }
      }
    }
    window.addEventListener('keydown', onKeyDown)

    return () => {
      disposed = true
      unlisten.forEach((off) => off())
      window.removeEventListener('keydown', onKeyDown)
    }
  }, [])

  return (
    <div className="h-full w-full bg-tint [html.no-backdrop_&]:bg-(--surface-solid)">
      <SearchBar ref={input} value={query} onChange={setQuery} />
    </div>
  )
}
