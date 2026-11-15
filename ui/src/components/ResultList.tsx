import { useCallback, useState } from 'react'
import type { RefObject } from 'react'
import type { Entry } from '../types'
import { createVisibility, VisibilityContext } from '../visibility'
import { ResultRow } from './ResultRow'

interface ResultListProps {
  entries: readonly Entry[]
  selected: number
  /** The single muted row shown instead of entries (no matches, a service state, an invalid query). */
  message: string | null
  onHover: (index: number) => void
  onOpen: (index: number) => void
  /** Receives the scrolling element (for scrolling and page sizes). */
  listRef: RefObject<HTMLDivElement | null>
}

export const LIST_ID = 'compass-results'

export function ResultList({ entries, selected, message, onHover, onOpen, listRef }: ResultListProps) {
  const [visibility] = useState(createVisibility)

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
    <div
      ref={attach}
      id={LIST_ID}
      role="listbox"
      aria-label="Results"
      className="results-scroll relative min-h-0 flex-1 overflow-y-auto py-2"
    >
      {entries.length === 0 && message !== null ? (
        <div role="status" className="mx-2 flex h-row items-center px-3 text-[14px] text-muted">
          <span className="truncate">{message}</span>
        </div>
      ) : (
        <VisibilityContext value={visibility}>
          {entries.map((entry, index) => (
            <ResultRow
              key={entry.path}
              entry={entry}
              index={index}
              selected={index === selected}
              onHover={onHover}
              onOpen={onOpen}
            />
          ))}
        </VisibilityContext>
      )}
    </div>
  )
}
