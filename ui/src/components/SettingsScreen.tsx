import { useEffect, useRef } from 'react'
import {
  CATEGORIES,
  DEFAULT_HOTKEY,
  desktopHotkeyRow,
  DEFAULT_KEYS,
  KEY_FIELDS,
  TITLES,
  categoryError,
  clearFeedback,
  rowFeedback,
  updateControl,
} from '../settings'
import { LINUX } from '../platform'
import { pointerMoved } from '../pointer'
import type { KeyField, Page, SettingsEvent, SettingsState, SubPage } from '../settings'
import type { Theme } from '../types'
import { HotkeyField, LinkButton, Segmented, SettingRow, Stepper, Switch, TextButton } from './controls'
import { Icon } from './icons'
import type { IconName } from './icons'
import { INDEX_HEADLINE, IndexScreen } from './IndexScreen'
import { LogoPlace } from './Logo'
import { Notices } from './Notices'

type Send = (event: SettingsEvent) => void

const CATEGORY: Readonly<Record<SubPage, { icon: IconName; summary: string }>> = {
  general: { icon: 'sliders', summary: 'Hotkey, shortcuts, theme, decorations, start at login' },
  search: { icon: 'search', summary: `Results, typo tolerance, ${LINUX ? 'system' : 'Windows'} settings, history` },
  index: { icon: 'hardDrive', summary: 'Files and folders by drive, problems, service' },
  updates: { icon: 'refresh', summary: 'Automatic checks, version' },
}

const THEMES: ReadonlyArray<{ value: Theme; label: string }> = [
  { value: 'system', label: 'System' },
  { value: 'light', label: 'Light' },
  { value: 'dark', label: 'Dark' },
]

export const CATEGORY_ID = (page: SubPage) => `settings-${page}`

export function SettingsHeader({ page, send }: { page: Page; send: Send }) {
  const title = TITLES[page]
  return (
    <div className="flex h-bar shrink-0 items-center px-[18px]">
      <LogoPlace />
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
  return (
    <span aria-hidden="true" className="control-box squircle grid size-7 shrink-0 place-items-center text-text [--r:7px]">
      <Icon name={CATEGORY[page].icon} />
    </span>
  )
}

function MainPage({ state, send }: { state: SettingsState; send: Send }) {
  return (
    <nav aria-label="Settings categories" className="flex flex-col py-2">
      {CATEGORIES.map((page, index) => {
        const flagged = categoryError(state, page)
        return (
          <button
            key={page}
            id={CATEGORY_ID(page)}
            type="button"
            onClick={() => send({ type: 'navigate', page })}
            onMouseMove={(event) => {
              if (pointerMoved(event)) send({ type: 'hover', index })
            }}
            onFocus={() => send({ type: 'hover', index })}
            className={`squircle mx-2 flex h-12 items-center gap-2 pr-3 pl-2 text-left outline-none [--r:8px] ${index === state.selected ? 'bg-selection' : ''}`}
          >
            <Tile page={page} />
            <span className="flex min-w-0 flex-1 flex-col pl-1">
              <span className="text-[14px] text-text">{TITLES[page]}</span>
              <span className="truncate text-[12px] text-faint">{CATEGORY[page].summary}</span>
            </span>
            {flagged && (
              <>
                <Icon name="circleAlert" className="category-flag shrink-0 text-error" />
                <span className="sr-only">, needs attention</span>
              </>
            )}
            <Icon name="chevronRight" className="shrink-0 text-faint" />
          </button>
        )
      })}
    </nav>
  )
}

const KEY_ROWS: Readonly<Record<KeyField, { label: string; description: string }>> = {
  open_key: { label: 'Open', description: 'Opens the selected result.' },
  open_folder_key: { label: 'Open folder', description: 'Shows the selected result in its folder.' },
  copy_path_key: { label: 'Copy path', description: "Copies the selected result's path." },
}

function GeneralPage({ state, send }: { state: SettingsState; send: Send }) {
  const view = state.view
  if (view === null) return null
  const settings = view.settings
  const desktop = view.desktop_hotkey && desktopHotkeyRow(view.desktop_hotkey)
  return (
    <>
      {desktop ? (
        <SettingRow id="hotkey" label="Hotkey" description={desktop.description}>
          <span className="text-[13px] text-muted">{desktop.keys}</span>
        </SettingRow>
      ) : (
        <SettingRow
          id="hotkey"
          label="Hotkey"
          description={
            LINUX
              ? `Shows and hides Compass. Backspace restores ${DEFAULT_HOTKEY}, Delete removes it.`
              : `Shows and hides Compass from anywhere. Backspace restores ${DEFAULT_HOTKEY}.`
          }
          feedback={rowFeedback(state, 'hotkey')}
        >
          <HotkeyField
            hotkey={settings.hotkey}
            recording={state.recording}
            onRecord={(on) => send({ type: 'record', on })}
            onHotkey={(hotkey) => send({ type: 'chord', hotkey })}
            onReset={() => send({ type: 'chord', hotkey: DEFAULT_HOTKEY })}
            onRemove={() => send({ type: 'chord', hotkey: '' })}
            onOrphan={(hotkey, virtualKey) => send({ type: 'orphan', hotkey, virtualKey })}
            labelledBy="hotkey-label"
            describedBy="hotkey-description"
          />
        </SettingRow>
      )}
      {KEY_FIELDS.map((field) => (
        <SettingRow
          key={field}
          id={field}
          label={KEY_ROWS[field].label}
          description={`${KEY_ROWS[field].description} Backspace restores ${DEFAULT_KEYS[field]}.`}
          feedback={rowFeedback(state, field)}
        >
          <HotkeyField
            bare
            hotkey={settings[field]}
            recording={state.recordingKey === field ? 'on' : 'off'}
            onRecord={(on) => send({ type: 'recordKey', field: on ? field : null })}
            onHotkey={(text) => send({ type: 'key', text })}
            onReset={() => send({ type: 'resetKey' })}
            onOrphan={(hotkey, virtualKey) => send({ type: 'orphan', hotkey, virtualKey })}
            labelledBy={`${field}-label`}
            describedBy={`${field}-description`}
          />
        </SettingRow>
      ))}
      <SettingRow id="theme" label="Theme" feedback={rowFeedback(state, 'theme')}>
        <Segmented
          value={settings.theme}
          options={THEMES}
          onChange={(theme) => send({ type: 'edit', edit: { field: 'theme', value: theme } })}
          labelledBy="theme-label"
        />
      </SettingRow>
      <SettingRow
        id="seasonal"
        label="Seasonal decorations"
        description="Christmas lights and snow from 22 to 28 December."
        feedback={rowFeedback(state, 'seasonal')}
      >
        <Switch
          checked={settings.seasonal}
          onChange={(on) => send({ type: 'edit', edit: { field: 'seasonal', value: on } })}
          labelledBy="seasonal-label"
          describedBy="seasonal-description"
        />
      </SettingRow>
      {view.installed && (
        <SettingRow
          id="autostart"
          label="Start at login"
          description={view.tray ? 'Opens hidden in the tray when you sign in.' : 'Runs hidden from when you sign in.'}
          feedback={rowFeedback(state, 'autostart')}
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
        feedback={rowFeedback(state, 'limit')}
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
        feedback={rowFeedback(state, 'fuzzy')}
      >
        <Switch
          checked={settings.fuzzy}
          onChange={(on) => send({ type: 'edit', edit: { field: 'fuzzy', value: on } })}
          labelledBy="fuzzy-label"
          describedBy="fuzzy-description"
        />
      </SettingRow>
      <SettingRow
        id="multi_word"
        label="Words in any order"
        description="Finds names containing every typed word, in any order."
        feedback={rowFeedback(state, 'multi_word')}
      >
        <Switch
          checked={settings.multi_word}
          onChange={(on) => send({ type: 'edit', edit: { field: 'multi_word', value: on } })}
          labelledBy="multi_word-label"
          describedBy="multi_word-description"
        />
      </SettingRow>
      <SettingRow
        id="currency"
        label="Currency conversion"
        description="Converts amounts such as 10 usd in eur with rates downloaded from the European Central Bank."
        feedback={rowFeedback(state, 'currency')}
      >
        <Switch
          checked={settings.currency}
          onChange={(on) => send({ type: 'edit', edit: { field: 'currency', value: on } })}
          labelledBy="currency-label"
          describedBy="currency-description"
        />
      </SettingRow>
      <SettingRow
        id="windows_settings"
        label={LINUX ? 'System settings' : 'Windows settings'}
        description={
          LINUX
            ? "Finds the pages of the desktop's settings, in GNOME and KDE."
            : "Finds the pages of Windows Settings, the settings on them and the Control Panel's tools."
        }
        feedback={rowFeedback(state, 'windows_settings')}
      >
        <Switch
          checked={settings.windows_settings}
          onChange={(on) => send({ type: 'edit', edit: { field: 'windows_settings', value: on } })}
          labelledBy="windows_settings-label"
          describedBy="windows_settings-description"
        />
      </SettingRow>
      <SettingRow
        id="history"
        label="Remember what you open"
        description="Ranks what you open higher next time, and suggests the :type, :kind and :in values you use most."
        feedback={rowFeedback(state, 'history')}
      >
        <Switch
          checked={settings.history}
          onChange={(on) => send({ type: 'edit', edit: { field: 'history', value: on } })}
          labelledBy="history-label"
          describedBy="history-description"
        />
      </SettingRow>
      <SettingRow
        id="clear"
        label="History"
        description="Forget the items and values remembered so far."
        feedback={clearFeedback(state)}
      >
        <TextButton
          tone="danger"
          disabled={!view.settings.history}
          busy={state.cleared?.pending ? 'Clearing the history' : null}
          onClick={() => send({ type: 'clearHistory', now: performance.now() })}
        >
          {state.confirm !== null ? 'Click again to clear' : 'Clear history'}
        </TextButton>
      </SettingRow>
    </>
  )
}

function UpdatesPage({ state, send }: { state: SettingsState; send: Send }) {
  const view = state.view
  if (view === null) return null
  const control = updateControl(state)
  const act = () => send(control.action === 'install' ? { type: 'install' } : { type: 'checkUpdates' })
  return (
    <>
      <SettingRow
        id="updates"
        label="Check for updates automatically"
        description={view.installed ? 'A minute after start, then daily.' : null}
        feedback={rowFeedback(state, 'updates')}
      >
        <Switch
          checked={view.settings.updates}
          onChange={(on) => send({ type: 'edit', edit: { field: 'updates', value: on } })}
          labelledBy="updates-label"
          describedBy={view.installed ? 'updates-description' : undefined}
        />
      </SettingRow>
      <SettingRow
        id="check"
        label="Updates"
        feedback={control.feedback}
        progress={state.updates.state === 'downloading' ? control.progress : undefined}
      >
        <TextButton busy={control.busy} onClick={act}>
          {control.label}
        </TextButton>
      </SettingRow>
      <SettingRow id="version" label="Version">
        <span className="text-[13px] text-muted tabular-nums select-text">{view.version}</span>
      </SettingRow>
      <div className="flex gap-4 px-5 pt-3">
        <LinkButton onClick={() => send({ type: 'openFile' })}>Open settings file</LinkButton>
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
    if (state.page === 'index') {
      document.getElementById(INDEX_HEADLINE)?.focus({ preventScroll: true })
      return
    }
    const first = element.querySelector<HTMLElement>('button:not(:disabled):not([tabindex="-1"]), input')
    first?.focus({ preventScroll: true })
  }, [state.signals.entered, ready])
  return body
}

export function SettingsBody({ state, send }: { state: SettingsState; send: Send }) {
  const body = useFocusOnEnter(state)
  const page = state.page
  if (page === null) return null
  const notices = [
    ...(state.failure !== null ? [{ kind: 'error' as const, message: state.failure }] : []),
    ...(state.view?.problem ? [{ kind: 'error' as const, message: state.view.problem }] : []),
  ]
  return (
    <div
      ref={body}
      key={state.entered}
      className={`${state.direction === 'back' ? 'page-back' : 'page-forward'} settings-scroll flex min-h-0 flex-1 flex-col overflow-y-auto`}
    >
      <Notices notices={notices} />
      {page === 'main' && <MainPage state={state} send={send} />}
      {page !== 'main' && <div className="flex flex-col py-1">{pageBody(page, state, send)}</div>}
    </div>
  )
}

function pageBody(page: SubPage, state: SettingsState, send: Send) {
  switch (page) {
    case 'general':
      return <GeneralPage state={state} send={send} />
    case 'search':
      return <SearchPage state={state} send={send} />
    case 'index':
      return <IndexScreen state={state} send={send} />
    case 'updates':
      return <UpdatesPage state={state} send={send} />
  }
}
