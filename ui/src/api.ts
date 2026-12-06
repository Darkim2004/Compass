import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import type { Appearance, ParseView, SearchReply, ServiceProbe } from './types'

export type { Appearance, Entry, ParseView, ReplyStatus, SearchReply, ServiceProbe } from './types'

let warned = false
export function warnOnce(error: unknown): void {
  if (!warned) {
    warned = true
    console.warn('Tauri is unavailable; running without the host.', error)
  }
}

function hasHost(): boolean {
  return '__TAURI_INTERNALS__' in window
}

export function errorMessage(error: unknown): string {
  if (!hasHost()) return 'The launcher host is unavailable'
  if (typeof error === 'string') return error
  if (error instanceof Error) return error.message
  return String(error)
}

function call<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  try {
    return invoke<T>(command, args)
  } catch (error) {
    return Promise.reject(error)
  }
}

function send(command: string, args?: Record<string, unknown>): void {
  call<void>(command, args).catch(warnOnce)
}

export function appearance(): Promise<Appearance> {
  return call<Appearance>('appearance')
}

export function hide(): void {
  send('hide')
}

export function search(text: string, seq: number, settled: boolean): Promise<void> {
  return call<void>('search', { text, seq, settled })
}

export function parse(text: string, settled: boolean): Promise<ParseView> {
  return call<ParseView>('parse', { text, settled })
}

export function probe(seq: number): Promise<void> {
  return call<void>('probe', { seq })
}

export function setView(view: 'bar' | 'results' | 'alert'): void {
  send('set_view', { view })
}

export function openSettings(): void {
  send('open_settings')
}

export function open(path: string, query: string | null): Promise<void> {
  return call<void>('open', { path, query })
}

export function reveal(path: string, query: string | null): Promise<void> {
  return call<void>('reveal', { path, query })
}

export function copyPath(path: string, query: string | null): Promise<void> {
  return call<void>('copy_path', { path, query })
}

export interface Handlers {
  appearance: (appearance: Appearance) => void
  shown: () => void
  hidden: () => void
  results: (reply: SearchReply) => void
  service: (probe: ServiceProbe) => void
}

function on<T>(event: string, handler: (payload: T) => void): () => void {
  let detached = false
  let unlisten: (() => void) | undefined
  try {
    // An event can arrive between detaching and the moment `listen` resolves.
    listen<T>(event, (e) => {
      if (!detached) handler(e.payload)
    })
      .then((off) => {
        if (detached) off()
        else unlisten = off
      })
      .catch(warnOnce)
  } catch (error) {
    warnOnce(error)
  }
  return () => {
    detached = true
    unlisten?.()
  }
}

export function subscribe(handlers: Handlers): () => void {
  const detach = [
    on<Appearance>('compass://appearance', handlers.appearance),
    on<null>('compass://shown', handlers.shown),
    on<null>('compass://hidden', handlers.hidden),
    on<SearchReply>('compass://results', handlers.results),
    on<ServiceProbe>('compass://service', handlers.service),
  ]
  return () => detach.forEach((off) => off())
}
