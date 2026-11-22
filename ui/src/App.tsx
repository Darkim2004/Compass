import { useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'
import type { MouseEvent as ReactMouseEvent } from 'react'
import * as api from './api'
import { AlertView } from './components/AlertView'
import { Footer } from './components/Footer'
import { Notices, StaleCaption, staleCaption } from './components/Notices'
import { LIST_ID, ResultList } from './components/ResultList'
import { forgetPointer, rowId } from './components/ResultRow'
import { SearchBar } from './components/SearchBar'
import { installMeasuringHook } from './measure'
import { announcement, emptyMessage, ghost, isStale, listedEntries, notices, viewOf } from './search'
import type { Notice } from './search'
import { changeText, connect, dispatch, getState, subscribe } from './store'
import type { Appearance, Entry } from './types'

// Layout numbers of the contract; the list's own padding above and below the rows.
const ROW_HEIGHT = 40
const LIST_PADDING = 8
// How long what was below the bar stays after the window starts closing
// over it: the window's 150 ms (`DURATION` in resize.rs) and a little more.
const LEAVE_MS = 200

/** What the area below the bar shows: enough to draw it again while the window closes over it. */
interface Below {
  view: 'results' | 'alert'
  notices: Notice[]
  stale: boolean
  /** The text the stale rows answer, when they are stale. */
  staleText: string | null
  entries: readonly Entry[]
  selected: number
  emptyRow: string | null
  fatal: { code: string | null; message: string | null }
}

// Module-level so the memoized rows always get the same functions.
const hoverRow = (index: number) => dispatch({ type: 'hover', index })
const openRow = (index: number) => dispatch({ type: 'click', index })
const removeChip = (index: number) => dispatch({ type: 'removeChip', index })
const retryNow = () => dispatch({ type: 'retryNow' })

function applyAppearance({ theme, backdrop }: Appearance) {
  const root = document.documentElement
  if (theme) root.dataset.theme = theme
  else delete root.dataset.theme
  root.classList.toggle('no-backdrop', !backdrop)
}

// Clicks on rows and the footer must not take the focus from the input.
function keepFocus(event: ReactMouseEvent) {
  event.preventDefault()
}

function fullyVisibleRows(list: HTMLElement | null): number {
  if (list === null) return 1
  return Math.max(1, Math.floor((list.clientHeight - 2 * LIST_PADDING) / ROW_HEIGHT))
}

// Scrolls only the list: `scrollIntoView` could also scroll the page itself.
function scrollIntoList(list: HTMLElement, row: HTMLElement) {
  const top = row.offsetTop - LIST_PADDING
  const bottom = row.offsetTop + row.offsetHeight + LIST_PADDING
  if (top < list.scrollTop) list.scrollTop = top
  else if (bottom > list.scrollTop + list.clientHeight) list.scrollTop = bottom - list.clientHeight
}

// Reads nothing from React state: everything goes through `dispatch`, which
// works on the store's current state, so the listener never sees stale values.
function onKeyDown(event: KeyboardEvent, input: HTMLInputElement | null, list: HTMLElement | null) {
  if (event.isComposing) return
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
      // Auto-repeat would open the same thing again.
      if (event.repeat) return
      if (event.ctrlKey && !event.shiftKey && !event.altKey && !event.metaKey) dispatch({ type: 'reveal' })
      else if (noCommand && !event.shiftKey) dispatch({ type: 'enter' })
      return
    case 'Escape':
      event.preventDefault()
      dispatch({ type: 'escape' })
      return
    case 'Tab':
      // Accept the completion or make the flag a chip; the focus stays.
      event.preventDefault()
      if (noCommand && !event.shiftKey) dispatch({ type: 'tab' })
      return
    case 'Backspace':
      // At the start of the input the last chip becomes text again.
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
  // Ctrl+Shift+C copies the selected path; plain Ctrl+C stays text copy.
  if (event.ctrlKey && event.shiftKey && !event.altKey && !event.metaKey && (event.code === 'KeyC' || event.key.toLowerCase() === 'c')) {
    event.preventDefault()
    if (!event.repeat) dispatch({ type: 'copyPath' })
    return
  }
  // Typing goes to the input even if something else took the focus.
  if (input !== null && document.activeElement !== input && noCommand && event.key.length === 1) input.focus()
}

export default function App() {
  const state = useSyncExternalStore(subscribe, getState)
  const input = useRef<HTMLInputElement>(null)
  const list = useRef<HTMLDivElement | null>(null)

  useEffect(() => {
    installMeasuringHook()
    const disconnect = connect(applyAppearance)
    const listener = (event: KeyboardEvent) => onKeyDown(event, input.current, list.current)
    window.addEventListener('keydown', listener)
    document.documentElement.addEventListener('mouseleave', forgetPointer)
    return () => {
      disconnect()
      window.removeEventListener('keydown', listener)
      document.documentElement.removeEventListener('mouseleave', forgetPointer)
    }
  }, [])

  // Each signal counter asks for its action once per increase.
  useEffect(() => {
    input.current?.focus()
    input.current?.select()
    // Shown again: the pointer may be anywhere by now.
    forgetPointer()
  }, [state.signals.focus])

  useLayoutEffect(() => {
    if (list.current !== null) list.current.scrollTop = 0
  }, [state.signals.scrollTop])

  // The text changed under the caret (a chip made or undone, a completion
  // accepted): put it where the state says.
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
    // Only a selection key asks for this (it reads `selected` of the same
    // render); a hover or a refresh must not scroll.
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

  // The window closes over what it showed (issue #69): when the view goes
  // back to the bar, the last results or fatal screen stay, inert, and fade
  // out while the window's edge sweeps up over them (resize.rs). Typing
  // again before that brings the live view back, fading in from where the
  // fade had got to rather than entering again.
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
        }
  const lastLive = useRef<Below | null>(null)
  useLayoutEffect(() => {
    if (live !== null) lastLive.current = live
  })
  const [seenView, setSeenView] = useState(windowView)
  const [leaving, setLeaving] = useState<Below | null>(null)
  const [returned, setReturned] = useState(false)
  if (windowView !== seenView) {
    // Adjusted while rendering, so that the leaving view never unmounts first.
    setSeenView(windowView)
    setLeaving(windowView === 'bar' ? lastLive.current : null)
    setReturned(leaving !== null && leaving.view === windowView)
  }
  useEffect(() => {
    if (leaving === null) return
    const timer = window.setTimeout(() => setLeaving(null), LEAVE_MS)
    return () => window.clearTimeout(timer)
  }, [leaving])
  const below = live ?? leaving
  const closing = live === null
  const motion = (enter: string) => (closing ? 'collapse-out' : returned ? 'come-back' : enter)

  return (
    <div className="flex h-full w-full flex-col bg-tint [html.no-backdrop_&]:bg-(--surface-solid)">
      <SearchBar
        ref={input}
        value={state.text}
        onChange={changeText}
        chips={state.chips}
        onRemoveChip={removeChip}
        ghost={ghost(state)}
        activeDescendant={active}
        controls={results ? LIST_ID : undefined}
      />
      {below?.view === 'alert' && (
        <div className={`${motion('alert-in')} flex min-h-0 flex-1 flex-col`} inert={closing} onMouseDown={keepFocus}>
          <AlertView code={below.fatal.code} message={below.fatal.message} onRetry={retryNow} />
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
          />
          <Footer onSettings={api.openSettings} />
        </div>
      )}
      {/* Always present, so each change is announced: the messages and the result count. */}
      <div role="status" className="sr-only">
        {announcement(state)}
      </div>
    </div>
  )
}
