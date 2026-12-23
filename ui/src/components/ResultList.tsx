import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react'
import type { MouseEvent, PointerEvent, RefObject, WheelEvent } from 'react'
import { createGesture } from '../drag'
import { canDrag } from '../search'
import type { Entry } from '../types'
import { createVisibility, VisibilityContext } from '../visibility'
import { ResultRow } from './ResultRow'

interface ResultListProps {
  entries: readonly Entry[]
  selected: number
  message: string | null
  stale: boolean
  label: string
  onHover: (index: number) => void
  onOpen: (index: number) => void
  onDrag: (press: number, path: string) => void
  onDragEnd: (press: number) => void
  listRef: RefObject<HTMLDivElement | null>
}

// One for the page: its press numbers only grow, which the host relies on.
const gesture = createGesture(Date.now())

function useRowDrag(entries: readonly Entry[], onOpen: ResultListProps['onOpen'], onDrag: ResultListProps['onDrag'], onDragEnd: ResultListProps['onDragEnd']) {
  const rows = useRef(entries)
  useLayoutEffect(() => {
    rows.current = entries
  })

  const end = useCallback(
    (press: number | null) => {
      if (press !== null) onDragEnd(press)
    },
    [onDragEnd],
  )

  useEffect(() => {
    // On the window: a fast pointer leaves the row, or the window, before its first move.
    const move = (event: globalThis.MouseEvent) => {
      if ((event.buttons & 1) === 0) return end(gesture.release())
      const start = gesture.move(event.clientX, event.clientY)
      if (start !== null) onDrag(start.press, start.path)
    }
    const release = () => end(gesture.release())
    window.addEventListener('mousemove', move)
    window.addEventListener('mouseup', release)
    window.addEventListener('blur', release)
    return () => {
      window.removeEventListener('mousemove', move)
      window.removeEventListener('mouseup', release)
      window.removeEventListener('blur', release)
      release()
    }
  }, [onDrag, end])

  const press = useCallback(
    (index: number, event: MouseEvent) => {
      if (event.button !== 0) return
      const entry = rows.current[index]
      end(gesture.press(entry !== undefined && canDrag(entry) ? entry.path : null, event.clientX, event.clientY))
    },
    [end],
  )

  const open = useCallback(
    (index: number) => {
      if (!gesture.swallowsClick()) onOpen(index)
    },
    [onOpen],
  )

  return { press, open }
}

export const LIST_ID = 'compass-results'

const LIST_PADDING = 8
const MIN_THUMB = 24
// `h-row`; the bar is 3 by 16 px, centred, 2 px inside the row's highlight.
const ROW_HEIGHT = 40
const BAR_TOP = 12

function SelectionBar({ entries, selected, list }: { entries: readonly Entry[]; selected: number; list: RefObject<HTMLDivElement | null> }) {
  const previous = useRef(entries)
  // Read before App scrolls the list to the row (a layout effect of this commit).
  const element = list.current
  const rowTop = LIST_PADDING + selected * ROW_HEIGHT
  const outOfView =
    element !== null &&
    (rowTop - LIST_PADDING < element.scrollTop || rowTop + ROW_HEIGHT + LIST_PADDING > element.scrollTop + element.clientHeight)
  const jump = previous.current !== entries || outOfView
  useLayoutEffect(() => {
    previous.current = entries
  })
  if (selected < 0 || selected >= entries.length) return null
  return (
    <div
      aria-hidden="true"
      data-jump={jump ? '' : undefined}
      style={{ translate: `0 ${LIST_PADDING + selected * ROW_HEIGHT + BAR_TOP}px` }}
      className="selection-bar selection-slide pointer-events-none absolute top-0 left-2.5 h-4 w-[3px] rounded-full"
    />
  )
}

function thumbGeometry(list: HTMLElement): { height: number; travel: number; range: number } | null {
  const range = list.scrollHeight - list.clientHeight
  if (range <= 0) return null
  const track = list.clientHeight - 2 * LIST_PADDING
  const height = Math.max(MIN_THUMB, Math.round((track * list.clientHeight) / list.scrollHeight))
  return { height, travel: track - height, range }
}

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
        className="group absolute top-0 right-0 flex w-2 justify-center"
      >
        <div className="h-full w-1 rounded-full bg-(--scrollbar) group-hover:bg-(--scrollbar-hover)" />
      </div>
    ),
  }
}

export function ResultList({ entries, selected, message, stale, label, onHover, onOpen, onDrag, onDragEnd, listRef }: ResultListProps) {
  const [visibility] = useState(createVisibility)
  const { press, open } = useRowDrag(entries, onOpen, onDrag, onDragEnd)
  const { place, thumb } = useOverlayThumb(listRef, entries.length)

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
              onPress={press}
              onOpen={open}
            />
          ))}
        </VisibilityContext>
        <SelectionBar entries={entries} selected={selected} list={listRef} />
      </div>
      {thumb}
    </div>
  )
}
