import { memo, useContext, useEffect, useReducer, useRef } from 'react'
import type { MouseEvent } from 'react'
import type { Entry, SettingRow } from '../types'
import { displayName, typeLabel } from '../fileTypes'
import { shellIconUrl, themeIcon, wantsShellIcon } from '../icons'
import { hasFailed, isLoaded, load, shellIconPixels } from '../nativeIcons'
import { parentPath, splitForEllipsis } from '../paths'
import { VisibilityContext } from '../visibility'

const HIDDEN = 0x2
const SYSTEM = 0x4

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
  stale: boolean
  onHover: (index: number) => void
  onPress: (index: number, event: MouseEvent) => void
  onOpen: (index: number) => void
}

let lastPointer: { x: number; y: number } | null = null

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

function SettingSymbol({ setting, faded }: { setting: SettingRow; faded: boolean }) {
  return (
    <span
      aria-hidden="true"
      data-own-font={setting.own_font ? '' : undefined}
      className={`setting-symbol flex size-5 shrink-0 items-center justify-center ${faded ? 'opacity-55' : ''}`}
    >
      {setting.symbol}
    </span>
  )
}

function context(entry: Entry): string {
  if (entry.setting !== undefined) return entry.setting.page ?? ''
  return entry.app === true ? '' : parentPath(entry.path)
}

export const ResultRow = memo(function ResultRow({ entry, index, selected, stale, onHover, onPress, onOpen }: ResultRowProps) {
  const parent = context(entry)
  const { head, tail } = splitForEllipsis(parent)
  const attribute = attributeLabel(entry.attributes)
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
      onMouseDown={(event) => onPress(index, event)}
      onClick={() => onOpen(index)}
      className={`squircle relative mx-2 flex h-row cursor-default items-center gap-3 px-3 [--r:8px] ${selected ? 'bg-selection' : ''}`}
    >
      {entry.setting === undefined || entry.setting.symbol === null ? (
        <RowIcon entry={entry} faded={faded} />
      ) : (
        <SettingSymbol setting={entry.setting} faded={faded} />
      )}
      <div className="flex min-w-0 flex-1 items-baseline gap-2 overflow-hidden">
        <span className={`max-w-full shrink-0 truncate text-[14px] ${attribute !== null || faded ? 'text-muted' : 'text-text'}`}>
          {displayName(entry)}
        </span>
        {parent !== '' && (
          <span className={`flex min-w-0 text-[12px] ${selected ? 'text-muted' : 'text-faint'}`}>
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
