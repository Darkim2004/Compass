import { useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'
import type { MouseEvent as ReactMouseEvent } from 'react'
import { AlertView } from './components/AlertView'
import { Hat, Lights, Snow, useMediaQuery } from './components/Festive'
import { Footer } from './components/Footer'
import { Notices, StaleCaption, staleCaption } from './components/Notices'
import { LIST_ID, ResultList } from './components/ResultList'
import { Logo } from './components/Logo'
import { rowId } from './components/ResultRow'
import { SearchBar } from './components/SearchBar'
import { CATEGORY_ID, SettingsBody, SettingsHeader } from './components/SettingsScreen'
import { installMeasuringHook } from './measure'
import {
  actionTarget,
  announcement,
  emptyMessage,
  ghost,
  isStale,
  listedEntries,
  notices,
  shownAnswer,
  viewOf,
} from './search'
import type { Notice } from './search'
import { keyPress } from './keyPress'
import { LINUX } from './platform'
import { forgetPointer } from './pointer'
import { CATEGORIES, isOpen, matchKey, updateAvailable, windowKey } from './settings'
import type { KeyField } from './settings'
import {
  cancelDrag,
  changeText,
  connect,
  dispatch,
  dispatchSettings,
  getSettings,
  getState,
  subscribe,
  subscribeSettings,
} from './store'
import type { Appearance, Entry } from './types'

// ROW_HEIGHT and LIST_PADDING are shared with layout.rs and theme.css.
const ROW_HEIGHT = 40
const LIST_PADDING = 8
// The window's 150 ms (`DURATION` in resize.rs) and a little more.
const LEAVE_MS = 200
const VK_COMMA = 188

const KEY_ACTIONS: Readonly<Record<KeyField, 'enter' | 'reveal' | 'copyPath'>> = {
  open_key: 'enter',
  open_folder_key: 'reveal',
  copy_path_key: 'copyPath',
}

interface Below {
  view: 'results' | 'alert'
  notices: Notice[]
  stale: boolean
  staleText: string | null
  entries: readonly Entry[]
  selected: number
  emptyRow: string | null
  fatal: { code: string | null; message: string | null }
  canAct: boolean
}

const hoverRow = (index: number) => dispatch({ type: 'hover', index })
const openRow = (index: number) => dispatch({ type: 'click', index })
const dragRow = (press: number, path: string) => dispatch({ type: 'drag', press, path })
const removeChip = (index: number) => dispatch({ type: 'removeChip', index })
const retryNow = () => dispatch({ type: 'retryNow' })
const openSettings = () => dispatchSettings({ type: 'open' })
const openUpdates = () => dispatchSettings({ type: 'open', page: 'updates' })
const sendSettings = dispatchSettings
const footerActions = {
  open: () => dispatch({ type: 'openSelected' }),
  reveal: () => dispatch({ type: 'reveal' }),
  copyPath: () => dispatch({ type: 'copyPath' }),
}

function applyAppearance({ theme, backdrop, season }: Appearance) {
  const root = document.documentElement
  root.classList.add('theme-swap')
  if (theme) root.dataset.theme = theme
  else delete root.dataset.theme
  if (season) root.dataset.season = season
  else delete root.dataset.season
  root.classList.toggle('no-backdrop', !backdrop)
  root.classList.toggle('own-corners', LINUX)
  void root.offsetHeight
  requestAnimationFrame(() => root.classList.remove('theme-swap'))
}

function keepFocus(event: ReactMouseEvent) {
  event.preventDefault()
}

function fullyVisibleRows(list: HTMLElement | null): number {
  if (list === null) return 1
  return Math.max(1, Math.floor((list.clientHeight - 2 * LIST_PADDING) / ROW_HEIGHT))
}

function scrollIntoList(list: HTMLElement, row: HTMLElement) {
  const top = row.offsetTop - LIST_PADDING
  const bottom = row.offsetTop + row.offsetHeight + LIST_PADDING
  if (top < list.scrollTop) list.scrollTop = top
  else if (bottom > list.scrollTop + list.clientHeight) list.scrollTop = bottom - list.clientHeight
}

function onSettingsKey(event: KeyboardEvent) {
  if (event.key === 'Escape') {
    event.preventDefault()
    dispatchSettings({ type: 'back' })
    return
  }
  const plain = !event.ctrlKey && !event.altKey && !event.metaKey && !event.shiftKey
  if (getSettings().page !== 'main' || !plain) return
  if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
    event.preventDefault()
    dispatchSettings({ type: 'move', delta: event.key === 'ArrowDown' ? 1 : -1 })
    document.getElementById(CATEGORY_ID(CATEGORIES[getSettings().selected]))?.focus()
  }
}

function onKeyDown(event: KeyboardEvent, input: HTMLInputElement | null, list: HTMLElement | null) {
  if (event.isComposing) return
  if (isOpen(getSettings())) {
    onSettingsKey(event)
    return
  }
  if (event.keyCode === VK_COMMA && event.ctrlKey && !event.altKey && !event.metaKey && !event.shiftKey) {
    event.preventDefault()
    if (!event.repeat) openSettings()
    return
  }
  const action = matchKey(getSettings().keys, keyPress(event))
  if (action !== null) {
    event.preventDefault()
    if (!event.repeat) dispatch({ type: KEY_ACTIONS[action] })
    return
  }
  const noCommand = !event.ctrlKey && !event.altKey && !event.metaKey
  switch (event.key) {
    case 'ArrowDown':
    case 'ArrowUp':
      if (!noCommand) return
      event.preventDefault()
      dispatch({ type: 'move', delta: event.key === 'ArrowDown' ? 1 : -1 })
      return
    case 'PageDown':
    case 'PageUp': {
      if (!noCommand) return
      event.preventDefault()
      const rows = fullyVisibleRows(list)
      dispatch({ type: 'move', delta: event.key === 'PageDown' ? rows : -rows })
      return
    }
    case 'Enter':
      event.preventDefault()
      return
    case 'Escape':
      event.preventDefault()
      dispatch({ type: 'escape', repeat: event.repeat })
      return
    case 'Tab':
      event.preventDefault()
      if (noCommand && !event.shiftKey) dispatch({ type: 'tab' })
      return
    case 'Backspace':
      if (
        noCommand &&
        input !== null &&
        document.activeElement === input &&
        input.selectionStart === 0 &&
        input.selectionEnd === 0 &&
        getState().chips.length > 0
      ) {
        event.preventDefault()
        dispatch({ type: 'unchip' })
      }
      return
  }
  if (input !== null && document.activeElement !== input && noCommand && event.key.length === 1) input.focus()
}

export default function App() {
  const state = useSyncExternalStore(subscribe, getState)
  const settings = useSyncExternalStore(subscribeSettings, getSettings)
  const input = useRef<HTMLInputElement>(null)
  const list = useRef<HTMLDivElement | null>(null)
  const [season, setSeason] = useState<Appearance['season']>(null)
  const highContrast = useMediaQuery('(forced-colors: active)')
  const festive = season === 'christmas' && !highContrast

  useEffect(() => {
    installMeasuringHook()
    const disconnect = connect((appearance) => {
      applyAppearance(appearance)
      setSeason(appearance.season)
    })
    const listener = (event: KeyboardEvent) => onKeyDown(event, input.current, list.current)
    window.addEventListener('keydown', listener)
    document.documentElement.addEventListener('mouseleave', forgetPointer)
    return () => {
      disconnect()
      window.removeEventListener('keydown', listener)
      document.documentElement.removeEventListener('mouseleave', forgetPointer)
    }
  }, [])

  useEffect(() => {
    input.current?.focus()
    input.current?.select()
    forgetPointer()
  }, [state.signals.focus])

  useEffect(() => {
    if (settings.signals.closed > 0) input.current?.focus()
  }, [settings.signals.closed])

  useLayoutEffect(() => {
    if (list.current !== null) list.current.scrollTop = 0
  }, [state.signals.scrollTop])

  useLayoutEffect(() => {
    const field = input.current
    if (field === null || state.signals.caret === 0) return
    const caret = getState().caret ?? field.value.length
    field.setSelectionRange(caret, caret)
  }, [state.signals.caret])

  const { selected } = state
  useLayoutEffect(() => {
    const row = document.getElementById(rowId(selected))
    if (list.current !== null && row !== null) scrollIntoList(list.current, row)
  }, [state.signals.reveal])

  const { shown, failure, revision, actionError, view: parse } = state
  const rows = useMemo(
    () => notices({ actionError, failure, revision, view: parse }),
    [actionError, failure, revision, parse],
  )
  const windowView = viewOf(state)
  const results = windowView === 'results'
  const stale = isStale(state)
  const entries = listedEntries(state)
  const active = results && selected >= 0 && selected < entries.length ? rowId(selected) : undefined

  const live: Below | null =
    windowView === 'bar'
      ? null
      : {
          view: windowView,
          notices: rows,
          stale,
          staleText: stale && shown !== null ? shown.text : null,
          entries,
          selected,
          emptyRow: emptyMessage(state),
          fatal: { code: state.fatal?.code ?? null, message: state.fatal?.message ?? null },
          canAct: actionTarget(state) !== null,
        }
  const lastLive = useRef<Below | null>(null)
  useLayoutEffect(() => {
    if (live !== null) lastLive.current = live
  })
  const [seenView, setSeenView] = useState(windowView)
  const [leaving, setLeaving] = useState<Below | null>(null)
  const [arrival, setArrival] = useState<'come-back' | 'page-back' | null>(null)
  if (windowView !== seenView) {
    setSeenView(windowView)
    setLeaving(windowView === 'bar' ? lastLive.current : null)
    setArrival(leaving !== null && leaving.view === windowView ? 'come-back' : null)
  }
  const settingsOpen = isOpen(settings)
  const update = updateAvailable(settings.updates)
  const [seenSettings, setSeenSettings] = useState(settingsOpen)
  if (settingsOpen !== seenSettings) {
    setSeenSettings(settingsOpen)
    setArrival(settingsOpen ? null : 'page-back')
  }
  useEffect(() => {
    if (leaving === null) return
    const timer = window.setTimeout(() => setLeaving(null), LEAVE_MS)
    return () => window.clearTimeout(timer)
  }, [leaving])
  const below = live ?? leaving
  const closing = live === null
  const motion = (enter: string) => (closing ? 'collapse-out' : (arrival ?? enter))

  return (
    <div className="flex h-full w-full flex-col bg-tint [html.no-backdrop_&]:bg-(--surface-solid)">
      <div className="relative shrink-0">
        {festive && (
          <>
            <Snow
              falling={
                state.visible && windowView === 'bar' && !settingsOpen && state.text === '' && state.chips.length === 0
              }
            />
            <Lights key={state.session} lit={state.visible} />
          </>
        )}
        {settings.page !== null ? (
          <SettingsHeader page={settings.page} send={sendSettings} />
        ) : (
          <SearchBar
            ref={input}
            value={state.text}
            onChange={changeText}
            chips={state.chips}
            onRemoveChip={removeChip}
            ghost={ghost(state)}
            answer={shownAnswer(state)?.value ?? null}
            activeDescendant={active}
            controls={results ? LIST_ID : undefined}
            windowKeys={settings.keys}
          />
        )}
        <Logo seeking={windowView === 'alert' && !settingsOpen} visible={state.visible} />
        <Hat />
      </div>
      {settingsOpen ? (
        <SettingsBody state={settings} send={sendSettings} />
      ) : (
        <>
          {below?.view === 'alert' && (
            <div className={`${motion('alert-in')} flex min-h-0 flex-1 flex-col`} inert={closing} onMouseDown={keepFocus}>
              <AlertView
                code={below.fatal.code}
                message={below.fatal.message}
                onRetry={retryNow}
                onSettings={openSettings}
                update={update}
                onUpdate={openUpdates}
                openKey={windowKey(settings.keys, 'open_key')}
              />
            </div>
          )}
          {below?.view === 'results' && (
            <div className={`${motion('expand-in')} flex min-h-0 flex-1 flex-col`} inert={closing} onMouseDown={keepFocus}>
              <Notices notices={below.notices} />
              {below.staleText !== null && <StaleCaption text={below.staleText} />}
              <ResultList
                listRef={list}
                entries={below.entries}
                selected={below.selected}
                message={below.emptyRow}
                stale={below.stale}
                label={below.staleText !== null ? staleCaption(below.staleText) : 'Results'}
                onHover={hoverRow}
                onOpen={openRow}
                onDrag={dragRow}
                onDragEnd={cancelDrag}
              />
              <Footer
                onSettings={openSettings}
                update={update}
                onUpdate={openUpdates}
                keys={settings.keys}
                actions={footerActions}
                canAct={below.canAct}
              />
            </div>
          )}
          <div role="status" className="sr-only">
            {announcement(state)}
          </div>
        </>
      )}
    </div>
  )
}
