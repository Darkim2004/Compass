import { useEffect, useRef } from 'react'
import compassIcon from '../assets/compass.svg?raw'
import { CATEGORIES, DEFAULT_HOTKEY, TITLES, fieldError, unsaved, updateText } from '../settings'
import type { Page, SettingsEvent, SettingsState, SubPage } from '../settings'
import type { ServiceState } from '../search'
import type { Field, Theme } from '../types'
import { HotkeyField, LinkButton, Segmented, SettingRow, Stepper, Switch, TextButton } from './controls'
import { Icon } from './icons'
import type { IconName } from './icons'
import { Notices } from './Notices'

type Send = (event: SettingsEvent) => void

const CATEGORY: Readonly<Record<SubPage, { icon: IconName; tile: string; summary: string }>> = {
  general: { icon: 'sliders', tile: 'tile-blue', summary: 'Hotkey, theme, start at login' },
  search: { icon: 'search', tile: 'tile-violet', summary: 'Results, typo tolerance, history' },
  updates: { icon: 'refresh', tile: 'tile-green', summary: 'Automatic checks, version, service' },
}

const THEMES: ReadonlyArray<{ value: Theme; label: string }> = [
  { value: 'system', label: 'System' },
  { value: 'light', label: 'Light' },
  { value: 'dark', label: 'Dark' },
]

const SERVICE: Readonly<Record<ServiceState, string>> = {
  ok: 'Running',
  down: 'Not reachable',
  unknown: 'Not checked yet',
}

export const CATEGORY_ID = (page: SubPage) => `settings-${page}`

function Header({ page, send }: { page: Page; send: Send }) {
  const title = TITLES[page]
  return (
    <div className="flex h-bar shrink-0 items-center px-[18px]">
      <div
        aria-hidden="true"
        className="size-6 shrink-0 text-muted [&>svg]:size-full"
        dangerouslySetInnerHTML={{ __html: compassIcon }}
      />
      <span aria-hidden="true" className="mr-1.5 ml-3 h-5 w-px shrink-0 bg-edge" />
      <button
        type="button"
        tabIndex={-1}
        aria-label={page === 'main' ? 'Back to search' : 'Back to settings'}
        title={page === 'main' ? 'Back to search' : 'Back to settings'}
        onClick={() => send({ type: 'back' })}
        className="back-button press squircle grid size-7 shrink-0 place-items-center text-muted [--r:6px] hover:bg-selection hover:text-text"
      >
        <Icon name="arrowLeft" className="back-arrow" />
      </button>
      <h1 className="ml-1.5 font-display text-[15px] font-semibold text-text">{title}</h1>
    </div>
  )
}

function Tile({ page }: { page: SubPage }) {
  const { icon, tile } = CATEGORY[page]
  return (
    <span aria-hidden="true" className={`tile ${tile} squircle grid size-7 shrink-0 place-items-center [--r:7px]`}>
      <Icon name={icon} />
    </span>
  )
}

function MainPage({ state, send }: { state: SettingsState; send: Send }) {
  return (
    <nav aria-label="Settings categories" className="flex flex-col py-2">
      {CATEGORIES.map((page, index) => (
        <button
          key={page}
          id={CATEGORY_ID(page)}
          type="button"
          onClick={() => send({ type: 'navigate', page })}
          onMouseMove={() => send({ type: 'hover', index })}
          onFocus={() => send({ type: 'hover', index })}
          className={`squircle mx-2 flex h-12 items-center gap-2 pr-3 pl-2 text-left outline-none [--r:8px] ${index === state.selected ? 'bg-selection' : ''}`}
        >
          <Tile page={page} />
          <span className="flex min-w-0 flex-1 flex-col pl-1">
            <span className="text-[14px] text-text">{TITLES[page]}</span>
            <span className="truncate text-[12px] text-faint">{CATEGORY[page].summary}</span>
          </span>
          <Icon name="chevronRight" className="shrink-0 text-faint" />
        </button>
      ))}
    </nav>
  )
}

function notSaved(state: SettingsState, field: Field): string | null {
  return fieldError(state, field) ?? (unsaved(state, field) ? 'Not saved yet' : null)
}

function GeneralPage({ state, send }: { state: SettingsState; send: Send }) {
  const view = state.view
  if (view === null) return null
  const settings = view.settings
  return (
    <>
      <SettingRow
        id="hotkey"
        label="Hotkey"
        description="Shows and hides Compass from anywhere. Backspace restores Alt+Space."
        error={view.hotkey_error}
      >
        <HotkeyField
          hotkey={settings.hotkey}
          recording={state.recording}
          onRecord={(on) => send({ type: 'record', on })}
          onHotkey={(hotkey) => send({ type: 'chord', hotkey })}
          onReset={() => send({ type: 'chord', hotkey: DEFAULT_HOTKEY })}
          labelledBy="hotkey-label"
          describedBy="hotkey-description"
        />
      </SettingRow>
      <SettingRow id="theme" label="Theme" error={notSaved(state, 'theme')}>
        <Segmented
          value={settings.theme}
          options={THEMES}
          onChange={(theme) => send({ type: 'edit', edit: { field: 'theme', value: theme } })}
          labelledBy="theme-label"
        />
      </SettingRow>
      {view.installed && (
        <SettingRow
          id="autostart"
          label="Start at login"
          description="Opens hidden in the tray when you sign in."
          error={notSaved(state, 'autostart')}
        >
          <Switch
            checked={settings.autostart}
            onChange={(on) => send({ type: 'edit', edit: { field: 'autostart', value: on } })}
            labelledBy="autostart-label"
            describedBy="autostart-description"
          />
        </SettingRow>
      )}
    </>
  )
}

function SearchPage({ state, send }: { state: SettingsState; send: Send }) {
  const view = state.view
  if (view === null) return null
  const settings = view.settings
  return (
    <>
      <SettingRow
        id="limit"
        label="Results per search"
        description="From 1 to 200."
        error={notSaved(state, 'limit')}
      >
        <Stepper
          value={settings.limit}
          min={1}
          max={200}
          onChange={(limit) => send({ type: 'edit', edit: { field: 'limit', value: limit } })}
          labelledBy="limit-label"
          describedBy="limit-description"
        />
      </SettingRow>
      <SettingRow
        id="fuzzy"
        label="Typo tolerance"
        description="Finds names despite typos in 3 or more typed characters."
        error={notSaved(state, 'fuzzy')}
      >
        <Switch
          checked={settings.fuzzy}
          onChange={(on) => send({ type: 'edit', edit: { field: 'fuzzy', value: on } })}
          labelledBy="fuzzy-label"
          describedBy="fuzzy-description"
        />
      </SettingRow>
      <SettingRow
        id="history"
        label="Remember filter values"
        description="Suggests the :type, :kind and :in values you use most."
        error={notSaved(state, 'history')}
      >
        <Switch
          checked={settings.history}
          onChange={(on) => send({ type: 'edit', edit: { field: 'history', value: on } })}
          labelledBy="history-label"
          describedBy="history-description"
        />
      </SettingRow>
      <SettingRow id="clear" label="Remembered values" description="Forget every value remembered so far.">
        <TextButton disabled={!view.settings.history} onClick={() => send({ type: 'clearHistory' })}>
          Clear history
        </TextButton>
      </SettingRow>
    </>
  )
}

function UpdatesPage({ state, send, service }: { state: SettingsState; send: Send; service: ServiceState }) {
  const view = state.view
  if (view === null) return null
  const busy = state.updates.state !== 'idle'
  return (
    <>
      <SettingRow
        id="updates"
        label="Check for updates automatically"
        description={view.installed ? 'A minute after start, then daily.' : 'Only an installed copy checks by itself.'}
        error={notSaved(state, 'updates')}
      >
        <Switch
          checked={view.settings.updates}
          onChange={(on) => send({ type: 'edit', edit: { field: 'updates', value: on } })}
          labelledBy="updates-label"
          describedBy="updates-description"
        />
      </SettingRow>
      <SettingRow id="check" label="Updates" description={updateText(state.updates)}>
        <TextButton disabled={busy} onClick={() => send({ type: 'checkUpdates' })}>
          Check now
        </TextButton>
      </SettingRow>
      <SettingRow id="version" label="Version">
        <span className="text-[13px] text-muted tabular-nums select-text">{view.version}</span>
      </SettingRow>
      <SettingRow id="service" label="Search service">
        <span className="text-[13px] text-muted">{SERVICE[service]}</span>
      </SettingRow>
      <div className="flex gap-4 px-5 pt-3">
        <LinkButton onClick={() => send({ type: 'openFile' })}>Open settings file</LinkButton>
        <LinkButton onClick={() => send({ type: 'openLogs' })}>Open log folder</LinkButton>
      </div>
    </>
  )
}

function useFocusOnEnter(state: SettingsState) {
  const body = useRef<HTMLDivElement>(null)
  const ready = state.view !== null
  useEffect(() => {
    const element = body.current
    if (element === null) return
    if (state.page === 'main') {
      document.getElementById(CATEGORY_ID(CATEGORIES[state.selected]))?.focus({ preventScroll: true })
      return
    }
    const first = element.querySelector<HTMLElement>('button:not(:disabled):not([tabindex="-1"]), input')
    first?.focus({ preventScroll: true })
  }, [state.signals.entered, ready])
  return body
}

export function SettingsScreen({
  state,
  send,
  service,
}: {
  state: SettingsState
  send: Send
  service: ServiceState
}) {
  const body = useFocusOnEnter(state)
  const page = state.page
  if (page === null) return null
  const notices = [
    ...(state.failure !== null ? [{ kind: 'error' as const, message: state.failure }] : []),
    ...(state.view?.problem ? [{ kind: 'error' as const, message: state.view.problem }] : []),
  ]
  return (
    <div className="flex h-full min-h-0 flex-col">
      <Header page={page} send={send} />
      <div
        ref={body}
        key={state.entered}
        className={`${state.direction === 'back' ? 'page-back' : 'page-forward'} settings-scroll flex min-h-0 flex-1 flex-col overflow-y-auto`}
      >
        <Notices notices={notices} />
        {page === 'main' && <MainPage state={state} send={send} />}
        {page !== 'main' && <div className="flex flex-col py-1">{pageBody(page, state, send, service)}</div>}
      </div>
    </div>
  )
}

function pageBody(page: SubPage, state: SettingsState, send: Send, service: ServiceState) {
  switch (page) {
    case 'general':
      return <GeneralPage state={state} send={send} />
    case 'search':
      return <SearchPage state={state} send={send} />
    case 'updates':
      return <UpdatesPage state={state} send={send} service={service} />
  }
}
