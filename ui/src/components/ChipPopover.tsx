import { useEffect, useLayoutEffect, useRef } from 'react'
import type { FocusEvent, KeyboardEvent } from 'react'
import { shown } from '../paths'

export interface HiddenChip {
  chip: string
  index: number
}

interface ChipPopoverProps {
  id: string
  items: readonly HiddenChip[]
  left: number
  originX: number
  focusFirst: boolean
  leaving: boolean
  onRemove: (index: number) => void
  onClose: (to: 'origin' | 'input' | null) => void
  passes: (event: KeyboardEvent) => boolean
}

export function splitChip(chip: string): { name: string; value: string } {
  const space = chip.indexOf(' ')
  return space < 0 ? { name: chip, value: '' } : { name: chip.slice(0, space), value: shown(chip.slice(space + 1)) }
}

export function ChipPopover({
  id,
  items,
  left,
  originX,
  focusFirst,
  leaving,
  onRemove,
  onClose,
  passes,
}: ChipPopoverProps) {
  const panel = useRef<HTMLDivElement>(null)
  const refocus = useRef<number | null>(focusFirst ? 0 : null)

  const buttons = () => [...(panel.current?.querySelectorAll<HTMLButtonElement>('button') ?? [])]

  useLayoutEffect(() => {
    const at = refocus.current
    if (at === null) return
    refocus.current = null
    const all = buttons()
    all[Math.min(at, all.length - 1)]?.focus()
  }, [items])

  useEffect(() => {
    if (leaving) return
    const outside = (event: MouseEvent) => {
      const target = event.target as Element | null
      if (target === null || panel.current?.contains(target) || target.closest(`[aria-controls="${id}"]`)) return
      onClose(null)
    }
    const away = () => onClose(null)
    document.addEventListener('mousedown', outside)
    window.addEventListener('blur', away)
    return () => {
      document.removeEventListener('mousedown', outside)
      window.removeEventListener('blur', away)
    }
  }, [id, onClose, leaving])

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (passes(event)) return
    const all = buttons()
    const at = all.indexOf(document.activeElement as HTMLButtonElement)
    switch (event.key) {
      case 'ArrowDown':
      case 'ArrowUp': {
        const step = event.key === 'ArrowDown' ? 1 : -1
        all[(at + step + all.length) % all.length]?.focus()
        break
      }
      case 'Delete':
      case 'Backspace':
      case 'Enter':
      case ' ':
        if (at < 0) return
        refocus.current = at
        onRemove(items[at].index)
        break
      case 'Escape':
      case 'ArrowRight':
        onClose('origin')
        break
      case 'Tab':
        onClose('input')
        break
      default:
        if (event.key.length === 1 && !event.ctrlKey && !event.altKey && !event.metaKey) onClose('input')
        return
    }
    event.preventDefault()
    event.stopPropagation()
  }

  const onBlur = (event: FocusEvent<HTMLDivElement>) => {
    if (!leaving && refocus.current === null && !event.currentTarget.contains(event.relatedTarget)) onClose(null)
  }

  return (
    <div
      ref={panel}
      id={leaving ? undefined : id}
      role="dialog"
      aria-label="More filters"
      data-chip-popover=""
      inert={leaving}
      onKeyDown={onKeyDown}
      onBlur={onBlur}
      style={{ left, transformOrigin: `${originX}px 0` }}
      className={`${leaving ? 'popover-out' : 'popover-in'} squircle popover-scroll absolute top-[46px] z-10 max-h-[calc(var(--visible,100vh)-54px)] w-max max-w-[400px] min-w-44 overflow-y-auto border border-edge bg-(--surface-solid) p-1 shadow-lg [--r:10px]`}
    >
      <ul className="flex flex-col">
        {items.map(({ chip, index }) => {
          const { name, value } = splitChip(chip)
          return (
            <li
              key={`${index}:${chip}`}
              className="squircle flex min-h-8 items-center gap-2 py-1 pr-1 pl-2.5 text-[13px] [--r:6px] has-[:focus-visible]:bg-selection"
            >
              <span className="min-w-0 flex-1 [overflow-wrap:anywhere]">
                <span className="text-muted">{name}</span>
                {value !== '' && <span className="text-text"> {value}</span>}
              </span>
              <button
                type="button"
                tabIndex={-1}
                aria-label={`Remove ${shown(chip)}`}
                onMouseDown={(event) => event.preventDefault()}
                onClick={() => onRemove(index)}
                className="squircle grid size-6 shrink-0 place-items-center text-faint outline-(--selection-edge) [--r:5px] hover:bg-selection hover:text-text focus-visible:text-text focus-visible:outline-2"
              >
                <svg viewBox="0 0 10 10" width="10" height="10" stroke="currentColor" strokeWidth="1.5" aria-hidden="true">
                  <path d="M1.75 1.75l6.5 6.5M8.25 1.75l-6.5 6.5" strokeLinecap="round" />
                </svg>
              </button>
            </li>
          )
        })}
      </ul>
    </div>
  )
}
