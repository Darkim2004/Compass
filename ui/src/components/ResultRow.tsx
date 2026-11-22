import { memo, useContext, useEffect, useReducer, useRef } from 'react'
import type { MouseEvent } from 'react'
import type { Entry } from '../types'
import { displayName, typeLabel } from '../fileTypes'
import { shellIconUrl, themeIcon, wantsShellIcon } from '../icons'
import { hasFailed, isLoaded, load, shellIconPixels } from '../nativeIcons'
import { parentPath, splitForEllipsis } from '../paths'
import { VisibilityContext } from '../visibility'

const HIDDEN = 0x2
const SYSTEM = 0x4

/** Said beside the type, so a hidden or system file is not told by its dimmer name alone. */
function attributeLabel(attributes: number): string | null {
  if ((attributes & SYSTEM) !== 0) return 'System'
  return (attributes & HIDDEN) !== 0 ? 'Hidden' : null
}

export function rowId(index: number): string {
  return `compass-row-${index}`
}

interface ResultRowProps {
  entry: Entry
  index: number
  selected: boolean
  /** The row answers the last valid query, not the text as it is (issue #21): dimmed unless selected. */
  stale: boolean
  onHover: (index: number) => void
  onOpen: (index: number) => void
}

// Only a real move of the pointer selects a row. Rows that appear or scroll
// under a still pointer also raise a mouse move, as does the window when it
// opens or grows under the pointer: the same position as before, or the
// first position known. So a move counts only against a known position, and
// the position is forgotten whenever the pointer may have moved unseen.
let lastPointer: { x: number; y: number } | null = null

/** The pointer left the window, or the window was hidden: where it is now is unknown. */
export function forgetPointer(): void {
  lastPointer = null
}

function pointerMoved(event: MouseEvent): boolean {
  const before = lastPointer
  lastPointer = { x: event.screenX, y: event.screenY }
  return before !== null && (before.x !== lastPointer.x || before.y !== lastPointer.y)
}

function RowIcon({ entry, faded }: { entry: Entry; faded: boolean }) {
  const visibility = useContext(VisibilityContext)
  const image = useRef<HTMLDivElement>(null)
  const [, rerender] = useReducer((n: number) => n + 1, 0)
  const native = wantsShellIcon(entry) ? shellIconUrl(entry.path, entry.modified, shellIconPixels()) : null
  const ready = native !== null && isLoaded(native)
  // A Windows icon already loaded when the row appeared shows at once; one
  // that arrives later fades in over the placeholder (issue #69).
  const readyAtFirst = useRef(ready)
  const arriving = ready && !readyAtFirst.current

  useEffect(() => {
    const element = image.current
    if (native === null || ready || hasFailed(native) || element === null || visibility === null) return
    let live = true
    const stop = visibility.watch(element, () => {
      void load(native).then((ok) => {
        if (ok && live) rerender()
      })
    })
    return () => {
      live = false
      stop()
    }
  }, [native, ready, visibility])

  return (
    <div ref={image} className={`relative size-5 shrink-0 ${faded ? 'opacity-55' : ''}`}>
      {(!ready || arriving) && (
        <img
          src={themeIcon(entry.name, entry.is_dir)}
          alt=""
          width={20}
          height={20}
          draggable={false}
          className={`icon-swap absolute inset-0 size-5 ${ready ? 'opacity-0' : ''}`}
        />
      )}
      {ready && (
        <img
          src={native}
          alt=""
          width={20}
          height={20}
          draggable={false}
          data-arriving={arriving ? '' : undefined}
          className="icon-swap absolute inset-0 size-5"
        />
      )}
    </div>
  )
}

export const ResultRow = memo(function ResultRow({ entry, index, selected, stale, onHover, onOpen }: ResultRowProps) {
  // An app row's path is its launch name in the Shell's app list: no folder to show.
  const parent = entry.app === true ? '' : parentPath(entry.path)
  const { head, tail } = splitForEllipsis(parent)
  const attribute = attributeLabel(entry.attributes)
  // Stale rows step down one text token each, and only their icon fades:
  // dimmed with opacity, their text fell below 4.5:1 (issue #69).
  const faded = stale && !selected

  const onMouseMove = (event: MouseEvent) => {
    if (pointerMoved(event)) onHover(index)
  }

  return (
    <div
      id={rowId(index)}
      role="option"
      aria-selected={selected}
      onMouseMove={onMouseMove}
      onClick={() => onOpen(index)}
      className={`squircle relative mx-2 flex h-row cursor-default items-center gap-3 px-3 [--r:8px] ${selected ? 'bg-selection' : ''}`}
    >
      <RowIcon entry={entry} faded={faded} />
      <div className="flex min-w-0 flex-1 items-baseline gap-2 overflow-hidden">
        {/* The name keeps its width; only when it alone is too long does it truncate. */}
        <span className={`max-w-full shrink-0 truncate text-[14px] ${attribute !== null || faded ? 'text-muted' : 'text-text'}`}>
          {displayName(entry)}
        </span>
        {parent !== '' && (
          <span className={`flex min-w-0 text-[12px] ${selected ? 'text-muted' : 'text-faint'}`}>
            {/* Middle ellipsis: the head gives way first, the tail (last folder) last. */}
            <span className="min-w-0 shrink-[9999] truncate">{head}</span>
            {tail !== '' && <span className="min-w-0 truncate">{tail}</span>}
          </span>
        )}
      </div>
      <span className={`shrink-0 text-[12px] ${faded ? 'text-faint' : 'text-muted'}`}>
        {attribute === null ? typeLabel(entry) : `${typeLabel(entry)} · ${attribute}`}
      </span>
    </div>
  )
})
