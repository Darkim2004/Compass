import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { getCurrentWindow } from '@tauri-apps/api/window'
import type {
  Appearance,
  CheckOutcome,
  DriveName,
  Edit,
  Field,
  IndexStatus,
  ParseView,
  RecordAnswer,
  RecordedHotkey,
  SearchReply,
  ServiceProbe,
  SettingsView,
  Surface,
  UpdateSnapshot,
  WindowKeys,
  WindowView,
} from './types'

export type { Appearance, Entry, ParseView, ReplyStatus, SearchReply, ServiceProbe, Surface } from './types'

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

export async function windowVisible(): Promise<boolean> {
  return getCurrentWindow().isVisible()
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

export function setView(view: WindowView): void {
  send('set_view', { view })
}

export function surface(): Promise<Surface> {
  return call<Surface>('surface')
}

export function surfacePainted(serial: number, sequence: number, height: number): void {
  send('surface_painted', { serial, sequence, height })
}

export function indexStatus(): Promise<IndexStatus> {
  return call<IndexStatus>('index_status')
}

export function driveNames(paths: string[]): Promise<DriveName[]> {
  return call<DriveName[]>('drive_names', { paths })
}

export function openSettingsFile(): void {
  send('open_settings_file')
}

export function openLogFolder(): Promise<void> {
  return call<void>('open_log_folder')
}

export function settingsOpen(): Promise<SettingsView> {
  return call<SettingsView>('settings_open')
}

export function settingsEdit(session: number, edit: Edit): Promise<SettingsView> {
  return call<SettingsView>('settings_edit', { session, edit })
}

export function settingsCommit(session: number): Promise<SettingsView> {
  return call<SettingsView>('settings_commit', { session })
}

export function settingsClose(session: number): Promise<void> {
  return call<void>('settings_close', { session })
}

export function settingsRecord(session: number, on: boolean, attempt: number): Promise<RecordAnswer> {
  return call<RecordAnswer>('settings_record', { session, on, attempt })
}

export function settingsTaken(
  session: number,
  field: Field,
  hotkey: string,
  virtualKey: number,
): Promise<SettingsView | null> {
  return call<SettingsView | null>('settings_taken', { session, field, hotkey, virtualKey })
}

export function settingsView(session: number): Promise<SettingsView | null> {
  return call<SettingsView | null>('settings_view', { session })
}

export function settingsSetHotkey(session: number, hotkey: string): Promise<SettingsView> {
  return call<SettingsView>('settings_set_hotkey', { session, hotkey })
}

export function clearHistory(): Promise<void> {
  return call<void>('clear_history')
}

export function checkUpdates(): Promise<CheckOutcome> {
  return call<CheckOutcome>('check_updates')
}

export function installUpdate(version: string): Promise<void> {
  return call<void>('install_update', { version })
}

export function updateStatus(): Promise<UpdateSnapshot> {
  return call<UpdateSnapshot>('update_status')
}

export function windowKeys(): Promise<WindowKeys> {
  return call<WindowKeys>('window_keys')
}

export const STALE = 'stale'

export function open(path: string, query: string | null): Promise<void> {
  return call<void>('open', { path, query })
}

export function reveal(path: string, query: string | null): Promise<void> {
  return call<void>('reveal', { path, query })
}

export function copyPath(path: string, query: string | null): Promise<void> {
  return call<void>('copy_path', { path, query })
}

export function drag(press: number, path: string, query: string | null): Promise<void> {
  return call<void>('drag', { press, path, query })
}

export function dragCancel(press: number): void {
  send('drag_cancel', { press })
}

export function copyText(value: string): Promise<void> {
  return call<void>('copy_text', { value })
}

export interface Handlers {
  appearance: (appearance: Appearance) => void
  shown: () => void
  hidden: () => void
  results: (reply: SearchReply) => void
  service: (probe: ServiceProbe) => void
  options: (generation: number) => void
  reparse: () => void
  updates: (snapshot: UpdateSnapshot) => void
  hotkeyRecorded: (recorded: RecordedHotkey) => void
  keys: (snapshot: WindowKeys) => void
  superKey: (held: boolean) => void
  typed: (character: string | null) => void
  surface: (surface: Surface) => void
}

interface Listening {
  off: () => void
  ready: Promise<void>
}

function on<T>(event: string, handler: (payload: T) => void): Listening {
  let detached = false
  let unlisten: (() => void) | undefined
  let ready: Promise<void> = Promise.resolve()
  try {
    // An event can arrive between detaching and the moment `listen` resolves.
    ready = listen<T>(event, (e) => {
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
  return {
    off: () => {
      detached = true
      unlisten?.()
    },
    ready,
  }
}

export interface Subscription {
  detach: () => void
  ready: Promise<void>
}

export function subscribe(handlers: Handlers): Subscription {
  const listening = [
    on<Appearance>('compass://appearance', handlers.appearance),
    on<null>('compass://shown', handlers.shown),
    on<null>('compass://hidden', handlers.hidden),
    on<SearchReply>('compass://results', handlers.results),
    on<ServiceProbe>('compass://service', handlers.service),
    on<number>('compass://options', handlers.options),
    on<null>('compass://reparse', handlers.reparse),
    on<UpdateSnapshot>('compass://updates', handlers.updates),
    on<RecordedHotkey>('compass://hotkey-recorded', handlers.hotkeyRecorded),
    on<WindowKeys>('compass://keys', handlers.keys),
    on<boolean>('compass://super', handlers.superKey),
    on<string | null>('compass://types', handlers.typed),
    on<Surface>('compass://surface', handlers.surface),
  ]
  return {
    detach: () => listening.forEach(({ off }) => off()),
    ready: Promise.all(listening.map(({ ready }) => ready)).then(() => undefined),
  }
}
