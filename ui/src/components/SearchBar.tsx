import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react'
import type { KeyboardEvent, Ref } from 'react'
import { ChipPopover, splitChip } from './ChipPopover'
import type { HiddenChip } from './ChipPopover'
import { LogoPlace } from './Logo'
import { keyPress, modified } from '../keyPress'
import { shown } from '../paths'
import { matchKey } from '../settings'
import type { WindowKeys } from '../types'

interface SearchBarProps {
  value: string
  onChange: (value: string, caret: number | null) => void
  chips: readonly string[]
  onRemoveChip: (index: number) => void
  ghost: string | null
  answer: string | null
  activeDescendant: string | undefined
  controls: string | undefined
  windowKeys: WindowKeys | null
  ref?: Ref<HTMLInputElement>
}

const CHIP_SHARE = 0.4
// `gap-1.5`.
const CHIP_GAP = 6
const FADE_PX = 24

const CHIP = 'squircle flex h-chip shrink-0 items-center bg-chip text-[14px] [--r:9px]'
// The 100 ms fade of `.popover-out` and a little more.
const POPOVER_LEAVE_MS = 120

interface Listed {
  items: HiddenChip[]
  left: number
  originX: number
}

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

function inputHint(
  chips: readonly string[],
  hidden: number,
  value: string,
  ghost: string | null,
  answer: string | null,
): string {
  const parts: string[] = []
  if (chips.length > 0) parts.push(`Filters: ${chips.map(shown).join(', ')}.`)
  if (hidden > 0) parts.push(`${hidden} more are listed under +${hidden}.`)
  if (chips.length > 0) parts.push('Left arrow at the start moves to the filters.')
  if (answer !== null) parts.push(`Tab puts ${answer} in the box.`)
  else if (ghost !== null) parts.push(`Tab completes ${(value.split(/\s/).pop() ?? '') + ghost.trimEnd()}.`)
  return parts.join(' ')
}

const CHIP_FOCUS = 'outline-(--selection-edge) -outline-offset-2 has-[:focus-visible]:outline-2'

function Chip({ chip, index, onRemove }: { chip: string; index: number; onRemove: () => void }) {
  const { name, value } = splitChip(chip)
  return (
    <span className={`${CHIP} ${CHIP_FOCUS} gap-1 pr-1 pl-2.5`}>
      <span className="text-muted [text-box:trim-both_cap_alphabetic]">{name}</span>
      {value !== '' && <span className="text-text [text-box:trim-both_cap_alphabetic]">{value}</span>}
      <button
        type="button"
        tabIndex={-1}
        data-chip={index}
        aria-label={`Remove ${shown(chip)}`}
        onMouseDown={(event) => event.preventDefault()}
        onClick={onRemove}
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
  answer,
  activeDescendant,
  controls,
  windowKeys,
  ref,
}: SearchBarProps) {
  const collapsed = useCollapsedChips(chips)
  const fade = useEdgeFade(`${chips.length}:${collapsed.hidden}`)
  const hint = inputHint(chips, collapsed.hidden, value, ghost, answer)
  const older = chips.slice(0, collapsed.hidden)
  const more = useRef<HTMLButtonElement>(null)
  const input = useRef<HTMLInputElement | null>(null)
  const [popover, setPopover] = useState<'mouse' | 'keyboard' | null>(null)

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
  useEffect(() => {
    if (popover !== null && older.length === 0) close(popover === 'keyboard' ? 'input' : null)
  }, [popover, older.length, close])
  useEffect(() => setPopover(null), [value])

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
    setWasOpen(open)
    setLeaving(open ? null : lastShown.current)
  }
  useEffect(() => {
    if (leaving === null) return
    const timer = window.setTimeout(() => setLeaving(null), POPOVER_LEAVE_MS)
    return () => window.clearTimeout(timer)
  }, [leaving])
  const listed = shown ?? leaving

  const stops = () => [...(fade.row.current?.querySelectorAll<HTMLButtonElement>('[data-more], [data-chip]') ?? [])]
  const refocus = useRef<number | 'input' | null>(null)
  useLayoutEffect(() => {
    const target = refocus.current
    if (target === null) return
    refocus.current = null
    const chip = target === 'input' ? null : fade.row.current?.querySelector<HTMLButtonElement>(`[data-chip="${target}"]`)
    if (chip) chip.focus()
    else focusInput('start')
  }, [chips, collapsed.hidden, fade.row, focusInput])

  const passes = (event: KeyboardEvent) => modified(event) && matchKey(windowKeys, keyPress(event)) !== null

  const onChipKey = (event: KeyboardEvent<HTMLDivElement>) => {
    if (passes(event)) return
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
          if (event.key !== 'Delete' && event.key !== 'Backspace') setPopover('keyboard')
        } else if (event.key !== 'ArrowDown') {
          refocus.current = chip < chips.length - 1 ? chip : 'input'
          onRemoveChip(chip)
        }
        break
      case 'ArrowUp':
        break
      default:
        if (event.key.length === 1 && !event.ctrlKey && !event.altKey && !event.metaKey) focusInput('end')
        return
    }
    event.preventDefault()
    event.stopPropagation()
  }

  const onInputKey = (event: KeyboardEvent<HTMLInputElement>) => {
    const field = event.currentTarget
    const atStart = field.selectionStart === 0 && field.selectionEnd === 0
    const plain = !event.shiftKey && !event.ctrlKey && !event.altKey && !event.metaKey
    if (event.key === 'ArrowLeft' && atStart && plain && chips.length > 0) {
      event.preventDefault()
      stops().at(-1)?.focus()
    } else if (event.key === 'Escape' && popover !== null) {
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
    <div ref={collapsed.bar} className="relative flex h-bar shrink-0 items-center gap-2.5 px-[18px]">
      <LogoPlace />
      {chips.length > 0 && (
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
          passes={passes}
        />
      )}
      <div ref={collapsed.copy} aria-hidden="true" inert className="invisible absolute top-0 left-0 flex gap-1.5">
        {chips.map((chip, index) => (
          <Chip key={`${index}:${chip}`} chip={chip} index={index} onRemove={() => {}} />
        ))}
        <span className={`${CHIP} px-2.5`}>+9</span>
      </div>
      <div className="relative min-w-0 flex-1">
        {ghost !== null && (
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
          onSelect={(e) => onChange(e.currentTarget.value, e.currentTarget.selectionStart)}
          placeholder={chips.length > 0 ? '' : 'Search files and apps'}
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
