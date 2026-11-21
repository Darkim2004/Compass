import { useCallback, useLayoutEffect, useRef, useState } from 'react'
import type { PointerEvent, RefObject, WheelEvent } from 'react'
import type { Entry } from '../types'
import { createVisibility, VisibilityContext } from '../visibility'
import { ResultRow } from './ResultRow'

interface ResultListProps {
  entries: readonly Entry[]
  selected: number
  /** The muted row shown instead of entries ("No matches"). */
  message: string | null
  /** The entries answer the last valid query, under an error (issue #21). */
  stale: boolean
  /** The listbox's name: "Results", or which query stale rows answer. */
  label: string
  onHover: (index: number) => void
  onOpen: (index: number) => void
  /** Receives the scrolling element (for scrolling and page sizes). */
  listRef: RefObject<HTMLDivElement | null>
}

export const LIST_ID = 'compass-results'

// The list's padding above and below the rows; the thumb runs between them.
const LIST_PADDING = 8
const MIN_THUMB = 24

/** The thumb's height and travel for the list as it is now, or null when it does not scroll. */
function thumbGeometry(list: HTMLElement): { height: number; travel: number; range: number } | null {
  const range = list.scrollHeight - list.clientHeight
  if (range <= 0) return null
  const track = list.clientHeight - 2 * LIST_PADDING
  const height = Math.max(MIN_THUMB, Math.round((track * list.clientHeight) / list.scrollHeight))
  return { height, travel: track - height, range }
}

/**
 * A thumb drawn over the rows' right margin instead of the native scrollbar,
 * which would take its width from the rows and move their right column
 * whenever the list scrolls. Written to the DOM directly: scrolling renders
 * nothing.
 */
function useOverlayThumb(list: RefObject<HTMLDivElement | null>, rowCount: number) {
  const thumb = useRef<HTMLDivElement>(null)
  const drag = useRef<{ pointer: number; startY: number; startTop: number } | null>(null)

  const place = useCallback(() => {
    const element = list.current
    const bar = thumb.current
    if (element === null || bar === null) return
    const geometry = thumbGeometry(element)
    if (geometry === null) {
      bar.style.display = 'none'
      return
    }
    const top = LIST_PADDING + (geometry.travel * element.scrollTop) / geometry.range
    bar.style.display = ''
    bar.style.height = `${geometry.height}px`
    bar.style.transform = `translateY(${top}px)`
  }, [list])

  // New rows, or a new window height.
  useLayoutEffect(() => {
    place()
    const element = list.current
    if (element === null) return
    const observer = new ResizeObserver(place)
    observer.observe(element)
    return () => observer.disconnect()
  }, [place, list, rowCount])

  const onPointerDown = (event: PointerEvent<HTMLDivElement>) => {
    if (event.button !== 0 || list.current === null) return
    event.currentTarget.setPointerCapture(event.pointerId)
    drag.current = { pointer: event.pointerId, startY: event.clientY, startTop: list.current.scrollTop }
  }
  const onPointerMove = (event: PointerEvent<HTMLDivElement>) => {
    const element = list.current
    const state = drag.current
    if (element === null || state === null || state.pointer !== event.pointerId) return
    const geometry = thumbGeometry(element)
    if (geometry === null || geometry.travel <= 0) return
    element.scrollTop = state.startTop + ((event.clientY - state.startY) * geometry.range) / geometry.travel
  }
  const onPointerUp = (event: PointerEvent<HTMLDivElement>) => {
    if (drag.current?.pointer === event.pointerId) drag.current = null
  }
  // The thumb is not inside the list, so the wheel over it is passed on.
  const onWheel = (event: WheelEvent<HTMLDivElement>) => {
    list.current?.scrollBy({ top: event.deltaY })
  }

  return {
    place,
    thumb: (
      <div
        ref={thumb}
        aria-hidden="true"
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
        onPointerUp={onPointerUp}
        onPointerCancel={onPointerUp}
        onWheel={onWheel}
        // In the 8px right of the rows' highlight; the hit area is the whole margin.
        className="group absolute top-0 right-0 flex w-2 justify-center"
      >
        <div className="h-full w-1 rounded-full bg-(--scrollbar) group-hover:bg-(--scrollbar-hover)" />
      </div>
    ),
  }
}

export function ResultList({ entries, selected, message, stale, label, onHover, onOpen, listRef }: ResultListProps) {
  const [visibility] = useState(createVisibility)
  const { place, thumb } = useOverlayThumb(listRef, entries.length)

  // The observer needs the scrolling element as its root.
  const attach = useCallback(
    (element: HTMLDivElement | null) => {
      visibility.setRoot(element)
      listRef.current = element
      return () => {
        visibility.setRoot(null)
        listRef.current = null
      }
    },
    [visibility, listRef],
  )

  return (
    <div className="relative flex min-h-0 flex-1 flex-col">
      {entries.length === 0 && message !== null && (
        // Outside the listbox, which holds options only; App's live region announces it.
        <div className="mx-2 mt-2 flex h-row shrink-0 items-center px-3 text-[14px] text-muted">
          <span className="truncate">{message}</span>
        </div>
      )}
      <div
        ref={attach}
        id={LIST_ID}
        role="listbox"
        aria-label={label}
        onScroll={place}
        className="results-scroll relative min-h-0 flex-1 overflow-y-auto py-2"
      >
        <VisibilityContext value={visibility}>
          {entries.map((entry, index) => (
            <ResultRow
              key={entry.path}
              entry={entry}
              index={index}
              selected={index === selected}
              stale={stale}
              onHover={onHover}
              onOpen={onOpen}
            />
          ))}
        </VisibilityContext>
      </div>
      {thumb}
    </div>
  )
}
