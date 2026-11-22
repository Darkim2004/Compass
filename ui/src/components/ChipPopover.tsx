import { useEffect, useLayoutEffect, useRef } from 'react'
import type { FocusEvent, KeyboardEvent } from 'react'

export interface HiddenChip {
  chip: string
  /** Its index among all the chips, for removal. */
  index: number
}

interface ChipPopoverProps {
  id: string
  /** The chips collapsed into "+N", oldest first. */
  items: readonly HiddenChip[]
  /** Where it opens, from the bar's left edge (under the "+N" chip). */
  left: number
  /** The "+N" chip's centre, from the popover's left edge: where it grows from. */
  originX: number
  /** Opened from the keyboard: the focus moves into it. */
  focusFirst: boolean
  /**
   * Closed, and fading out (issue #69): inert, without its id, and deaf to
   * clicks and keys, until SearchBar drops it.
   */
  leaving: boolean
  onRemove: (index: number) => void
  /**
   * Where the focus goes: back to "+N" (`origin`), to the text (`input`, for
   * Tab and typing), or nowhere (a click outside, the window left).
   */
  onClose: (to: 'origin' | 'input' | null) => void
}

/** A chip's name (`:type`) and value (`pdf`), as the parser wrote it. */
export function splitChip(chip: string): { name: string; value: string } {
  const space = chip.indexOf(' ')
  return space < 0 ? { name: chip, value: '' } : { name: chip.slice(0, space), value: chip.slice(space + 1) }
}

/**
 * The chips collapsed into "+N", listed under it (issue #69), each with its
 * ×. Opened by a click on "+N", or from the keyboard on "+N" (Enter, Space
 * or ↓), which moves the focus to the first ×: ↑ and ↓ move between them,
 * Delete, Backspace or Enter removes one, Esc or → goes back to "+N", Tab
 * or typing to the text. A click outside closes it. Taller than the window
 * allows, it scrolls.
 */
export function ChipPopover({ id, items, left, originX, focusFirst, leaving, onRemove, onClose }: ChipPopoverProps) {
  const panel = useRef<HTMLDivElement>(null)
  // The position to focus after a removal from the keyboard.
  const refocus = useRef<number | null>(focusFirst ? 0 : null)

  const buttons = () => [...(panel.current?.querySelectorAll<HTMLButtonElement>('button') ?? [])]

  useLayoutEffect(() => {
    const at = refocus.current
    if (at === null) return
    refocus.current = null
    const all = buttons()
    all[Math.min(at, all.length - 1)]?.focus()
  }, [items])

  // A click anywhere else closes it; so does the window losing the focus.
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
        // Typing goes back to the text, which takes the key.
        if (event.key.length === 1 && !event.ctrlKey && !event.altKey && !event.metaKey) onClose('input')
        return
    }
    event.preventDefault()
    // The window's keys (Esc clears the text, the arrows move the rows) are not for here.
    event.stopPropagation()
  }

  // The focus left for something outside (onClose has already moved it where it goes).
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
      className={`${leaving ? 'popover-out' : 'popover-in'} squircle popover-scroll absolute top-[46px] z-10 max-h-[calc(100vh-54px)] w-max max-w-[400px] min-w-44 overflow-y-auto border border-edge bg-(--surface-solid) p-1 shadow-lg [--r:10px]`}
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
                aria-label={`Remove ${chip}`}
                // A click keeps the focus where it was (the input).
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
