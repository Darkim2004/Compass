import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react'
import type { KeyboardEvent, Ref } from 'react'
import compassIcon from '../assets/compass.svg?raw'
import { ChipPopover, splitChip } from './ChipPopover'
import type { HiddenChip } from './ChipPopover'

interface SearchBarProps {
  value: string
  onChange: (value: string, caret: number | null) => void
  /** The finished flags, drawn as chips before the input (issue #61). */
  chips: readonly string[]
  onRemoveChip: (index: number) => void
  /** The rest of the word being typed, drawn faint after the text (issue #62). */
  ghost: string | null
  /** The id of the selected row, for screen readers. */
  activeDescendant: string | undefined
  /** The id of the list the input controls, when it is shown. */
  controls: string | undefined
  ref?: Ref<HTMLInputElement>
}

/** The share of the bar the chips may take before the older ones collapse into "+N". */
const CHIP_SHARE = 0.4
/** The gap between chips (`gap-1.5`). */
const CHIP_GAP = 6
/** The width of the fade over chips scrolled out of sight. */
const FADE_PX = 24

const CHIP = 'squircle flex h-chip shrink-0 items-center bg-chip text-[14px] [--r:9px]'
// How long a closed chip list stays: its 100 ms fade (`.popover-out`) and a little more.
const POPOVER_LEAVE_MS = 120

/** The chip list as drawn: what it lists and where. */
interface Listed {
  items: HiddenChip[]
  left: number
  originX: number
}

/**
 * Fades the edge of the chip row past which chips are scrolled out of sight
 * (it scrolls without a scrollbar when even the newest chip is wider than
 * its room), so hidden chips have a visible cue. Written to the element's style: scrolling
 * renders nothing.
 */
function useEdgeFade(shown: string) {
  const row = useRef<HTMLDivElement>(null)
  const update = useCallback(() => {
    const element = row.current
    if (element === null) return
    const hiddenEnd = element.scrollWidth - element.clientWidth - element.scrollLeft
    element.style.setProperty('--fade-start', element.scrollLeft > 0 ? `${FADE_PX}px` : '0px')
    element.style.setProperty('--fade-end', hiddenEnd > 1 ? `${FADE_PX}px` : '0px')
  }, [])
  useLayoutEffect(update, [update, shown])
  return { row, update }
}

/**
 * How many of the oldest chips collapse into "+N" (issue #69): the newest
 * ones that fit in `CHIP_SHARE` of the bar stay, always at least one, so
 * the text keeps its room and the chip just made is in reach. Measured on
 * an invisible copy of every chip; ChipPopover lists the collapsed ones.
 */
function useCollapsedChips(chips: readonly string[]) {
  const bar = useRef<HTMLDivElement>(null)
  const copy = useRef<HTMLDivElement>(null)
  const [hidden, setHidden] = useState(0)

  useLayoutEffect(() => {
    const room = bar.current?.clientWidth
    const measured = copy.current
    if (room === undefined || measured === null || chips.length === 0) {
      setHidden(0)
      return
    }
    // The copy holds every chip, then a "+9" for the counter's width.
    const widths = [...measured.children].map((element) => element.getBoundingClientRect().width)
    const more = widths.pop() ?? 0
    const cap = room * CHIP_SHARE
    let used = 0
    let shown = 0
    for (let index = chips.length - 1; index >= 0; index -= 1) {
      const width = widths[index] + (shown > 0 ? CHIP_GAP : 0)
      const counter = index > 0 ? CHIP_GAP + more : 0
      if (shown > 0 && used + width + counter > cap) break
      used += width
      shown += 1
    }
    setHidden(chips.length - shown)
  }, [chips])

  return { bar, copy, hidden }
}

/** What a screen reader hears after the input's name: the chips, the key for "+N", and what Tab completes. */
function inputHint(chips: readonly string[], hidden: number, value: string, ghost: string | null): string {
  const parts: string[] = []
  if (chips.length > 0) parts.push(`Filters: ${chips.join(', ')}.`)
  if (hidden > 0) parts.push(`${hidden} more are listed under +${hidden}.`)
  if (chips.length > 0) parts.push('Left arrow at the start moves to the filters.')
  if (ghost !== null) parts.push(`Tab completes ${(value.split(/\s/).pop() ?? '') + ghost.trimEnd()}.`)
  return parts.join(' ')
}

// The keyboard's ring on a chip or "+N": inset, since the row clips what
// overflows it; `--selection-edge` keeps 3:1 against the chip and the bar.
const CHIP_FOCUS = 'outline-(--selection-edge) -outline-offset-2 has-[:focus-visible]:outline-2'

function Chip({ chip, index, onRemove }: { chip: string; index: number; onRemove: () => void }) {
  const { name, value } = splitChip(chip)
  return (
    <span className={`${CHIP} ${CHIP_FOCUS} gap-1 pr-1 pl-2.5`}>
      {/* Trimmed to the capitals, so the text and the ✕ are centred on the same line. */}
      <span className="text-muted [text-box:trim-both_cap_alphabetic]">{name}</span>
      {value !== '' && <span className="text-text [text-box:trim-both_cap_alphabetic]">{value}</span>}
      <button
        type="button"
        tabIndex={-1}
        data-chip={index}
        aria-label={`Remove ${chip}`}
        onMouseDown={(event) => event.preventDefault()}
        onClick={onRemove}
        // The ring is the chip's (CHIP_FOCUS), around its name too.
        className="squircle grid size-5 place-items-center text-faint [--r:5px] hover:bg-selection hover:text-text focus-visible:text-text focus-visible:outline-none"
      >
        <svg viewBox="0 0 10 10" width="10" height="10" stroke="currentColor" strokeWidth="1.5" aria-hidden="true">
          <path d="M1.75 1.75l6.5 6.5M8.25 1.75l-6.5 6.5" strokeLinecap="round" />
        </svg>
      </button>
    </span>
  )
}

export function SearchBar({
  value,
  onChange,
  chips,
  onRemoveChip,
  ghost,
  activeDescendant,
  controls,
  ref,
}: SearchBarProps) {
  const collapsed = useCollapsedChips(chips)
  const fade = useEdgeFade(`${chips.length}:${collapsed.hidden}`)
  const hint = inputHint(chips, collapsed.hidden, value, ghost)
  const older = chips.slice(0, collapsed.hidden)
  const more = useRef<HTMLButtonElement>(null)
  const input = useRef<HTMLInputElement | null>(null)
  // Open from a click (the focus stays in the input) or from the keyboard (it moves in).
  const [popover, setPopover] = useState<'mouse' | 'keyboard' | null>(null)

  /** The text, with the caret at its start (next to the chips) or its end. */
  const focusInput = useCallback((at: 'start' | 'end') => {
    const field = input.current
    if (field === null) return
    field.focus()
    const caret = at === 'start' ? 0 : field.value.length
    field.setSelectionRange(caret, caret)
  }, [])
  const close = useCallback(
    (to: 'origin' | 'input' | null) => {
      setPopover(null)
      if (to === 'origin') (more.current ?? input.current)?.focus()
      else if (to === 'input') input.current?.focus()
    },
    [],
  )
  // Nothing left to list: it closes, the focus back in the text.
  useEffect(() => {
    if (popover !== null && older.length === 0) close(popover === 'keyboard' ? 'input' : null)
  }, [popover, older.length, close])
  // Editing the text closes it.
  useEffect(() => setPopover(null), [value])

  // Closed, the list fades out where it was (issue #69): kept as it was last
  // shown, inert, until the fade is over; opened again first, it comes back.
  const open = popover !== null && older.length > 0
  const shown: Listed | null = open
    ? {
        items: older.map((chip, index) => ({ chip, index })),
        left: more.current?.offsetLeft ?? 0,
        originX: (more.current?.offsetWidth ?? 0) / 2,
      }
    : null
  const lastShown = useRef<Listed | null>(null)
  useLayoutEffect(() => {
    if (shown !== null) lastShown.current = shown
  })
  const [wasOpen, setWasOpen] = useState(open)
  const [leaving, setLeaving] = useState<Listed | null>(null)
  if (open !== wasOpen) {
    // Adjusted while rendering, so that the list never unmounts first.
    setWasOpen(open)
    setLeaving(open ? null : lastShown.current)
  }
  useEffect(() => {
    if (leaving === null) return
    const timer = window.setTimeout(() => setLeaving(null), POPOVER_LEAVE_MS)
    return () => window.clearTimeout(timer)
  }, [leaving])
  const listed = shown ?? leaving

  // The keyboard among the chips (issue #69): the "+N" and each chip's ×, in
  // order, are reached with ← from the start of the text.
  const stops = () => [...(fade.row.current?.querySelectorAll<HTMLButtonElement>('[data-more], [data-chip]') ?? [])]
  // After a removal from the keyboard: the chip index to focus, or the text.
  const refocus = useRef<number | 'input' | null>(null)
  useLayoutEffect(() => {
    const target = refocus.current
    if (target === null) return
    refocus.current = null
    const chip = target === 'input' ? null : fade.row.current?.querySelector<HTMLButtonElement>(`[data-chip="${target}"]`)
    if (chip) chip.focus()
    else focusInput('start')
  }, [chips, collapsed.hidden, fade.row, focusInput])

  const onChipKey = (event: KeyboardEvent<HTMLDivElement>) => {
    const all = stops()
    const at = all.indexOf(document.activeElement as HTMLButtonElement)
    if (at < 0) return
    const stop = all[at]
    const chip = stop.dataset.chip === undefined ? null : Number(stop.dataset.chip)
    switch (event.key) {
      case 'ArrowLeft':
        all[at - 1]?.focus()
        break
      case 'ArrowRight':
        if (at + 1 < all.length) all[at + 1].focus()
        else focusInput('start')
        break
      case 'Home':
        all[0].focus()
        break
      case 'End':
      case 'Escape':
      case 'Tab':
        focusInput('start')
        break
      case 'Delete':
      case 'Backspace':
      case 'Enter':
      case ' ':
      case 'ArrowDown':
        if (chip === null) {
          // "+N": its list, with the focus on the first of them.
          if (event.key !== 'Delete' && event.key !== 'Backspace') setPopover('keyboard')
        } else if (event.key !== 'ArrowDown') {
          // The chip that takes its place (the next newer one), or the text.
          refocus.current = chip < chips.length - 1 ? chip : 'input'
          onRemoveChip(chip)
        }
        break
      case 'ArrowUp':
        break
      default:
        // Typing goes back to the text, which takes the key.
        if (event.key.length === 1 && !event.ctrlKey && !event.altKey && !event.metaKey) focusInput('end')
        return
    }
    event.preventDefault()
    // The window's keys (Esc clears, Enter opens, the arrows move the rows) are not for here.
    event.stopPropagation()
  }

  const onInputKey = (event: KeyboardEvent<HTMLInputElement>) => {
    const field = event.currentTarget
    const atStart = field.selectionStart === 0 && field.selectionEnd === 0
    const plain = !event.shiftKey && !event.ctrlKey && !event.altKey && !event.metaKey
    if (event.key === 'ArrowLeft' && atStart && plain && chips.length > 0) {
      // Into the chips, on the newest.
      event.preventDefault()
      stops().at(-1)?.focus()
    } else if (event.key === 'Escape' && popover !== null) {
      // Esc closes the list first; the window's Esc (clear, then hide) waits.
      event.preventDefault()
      event.stopPropagation()
      setPopover(null)
    }
  }
  const setInput = (element: HTMLInputElement | null) => {
    input.current = element
    if (typeof ref === 'function') ref(element)
    else if (ref) ref.current = element
  }
  return (
    // The icon's centre and the text's start line up with the rows' icon and name (30px and 52px).
    <div ref={collapsed.bar} className="relative flex h-bar shrink-0 items-center gap-2.5 px-[18px]">
      {/* Inlined so the icon follows currentColor. */}
      <span
        aria-hidden="true"
        className="size-6 shrink-0 text-muted [&>svg]:size-full"
        dangerouslySetInnerHTML={{ __html: compassIcon }}
      />
      {chips.length > 0 && (
        // A row of its own before the input: spans drawn over an input lose
        // the caret's place once they have padding.
        <div
          ref={fade.row}
          onScroll={fade.update}
          onKeyDown={onChipKey}
          className="chip-row flex max-w-[60%] shrink-0 items-center gap-1.5 overflow-x-auto"
        >
          {older.length > 0 && (
            <button
              type="button"
              tabIndex={-1}
              ref={more}
              data-more=""
              aria-label={`${older.length} more filters`}
              aria-haspopup="dialog"
              aria-expanded={popover !== null}
              // Only while the list exists.
              aria-controls={popover !== null ? 'compass-more-chips' : undefined}
              onMouseDown={(event) => event.preventDefault()}
              onClick={() => setPopover(popover === null ? 'mouse' : null)}
              className={`${CHIP} px-2.5 text-muted outline-(--selection-edge) -outline-offset-2 hover:bg-selection hover:text-text focus-visible:text-text focus-visible:outline-2`}
            >
              <span className="[text-box:trim-both_cap_alphabetic]">+{older.length}</span>
            </button>
          )}
          {chips.map((chip, index) =>
            index < collapsed.hidden ? null : (
              <Chip key={`${index}:${chip}`} chip={chip} index={index} onRemove={() => onRemoveChip(index)} />
            ),
          )}
        </div>
      )}
      {listed !== null && (
        <ChipPopover
          id="compass-more-chips"
          items={listed.items}
          left={listed.left}
          originX={listed.originX}
          focusFirst={popover === 'keyboard'}
          leaving={!open}
          onRemove={onRemoveChip}
          onClose={close}
        />
      )}
      {/* Every chip, invisible and out of the layout, to measure what fits. */}
      <div ref={collapsed.copy} aria-hidden="true" inert className="invisible absolute top-0 left-0 flex gap-1.5">
        {chips.map((chip, index) => (
          <Chip key={`${index}:${chip}`} chip={chip} index={index} onRemove={() => {}} />
        ))}
        <span className={`${CHIP} px-2.5`}>+9</span>
      </div>
      <div className="relative min-w-0 flex-1">
        {ghost !== null && (
          // Same font and box as the input: the typed text, invisible, then
          // the completion in faint.
          <div
            aria-hidden="true"
            className="pointer-events-none absolute inset-0 overflow-hidden font-display text-[20px] whitespace-pre"
          >
            <span className="invisible">{value}</span>
            <span className="text-faint">{ghost}</span>
          </div>
        )}
        <input
          id="compass-input"
          ref={setInput}
          onKeyDown={onInputKey}
          value={value}
          onChange={(e) => onChange(e.target.value, e.target.selectionStart)}
          // A caret moved without typing: the ghost shows only at the end.
          onSelect={(e) => onChange(e.currentTarget.value, e.currentTarget.selectionStart)}
          placeholder={chips.length > 0 ? '' : 'Search files and apps'}
          // The placeholder goes with the first chip; the name stays.
          aria-label="Search files and apps"
          aria-describedby={hint === '' ? undefined : 'compass-input-hint'}
          role="combobox"
          aria-expanded={controls !== undefined}
          aria-controls={controls}
          aria-activedescendant={activeDescendant}
          aria-autocomplete="both"
          spellCheck={false}
          autoComplete="off"
          autoFocus
          className="relative w-full border-0 bg-transparent font-display text-[20px] text-text outline-none select-text placeholder:text-faint"
        />
        <span id="compass-input-hint" className="sr-only">
          {hint}
        </span>
      </div>
    </div>
  )
}
