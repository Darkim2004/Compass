import { useEffect, useRef, useState } from 'react'
import type { KeyboardEvent, ReactNode } from 'react'
import { hotkeyParts, readChord } from '../settings'
import type { Recording } from '../settings'
import { Icon } from './icons'
import { Keycap } from './Keycap'

const FOCUS_RING = 'focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-(--selection-edge)'

export function SettingRow({
  label,
  description,
  note,
  error,
  children,
  id,
}: {
  label: string
  description?: string | null
  note?: string | null
  error?: string | null
  children: ReactNode
  id: string
}) {
  return (
    <div className="setting-row mx-5 flex min-h-12 items-center gap-4 py-2">
      <div className="flex min-w-0 flex-1 flex-col gap-0.5">
        <span id={`${id}-label`} className="text-[14px] text-text">
          {label}
        </span>
        {description && (
          <span id={`${id}-description`} className="text-[12px] text-faint">
            {description}
          </span>
        )}
        {note && <span className="text-[12px] text-faint">{note}</span>}
        {error && (
          <span role="alert" className="text-[12px] text-error">
            {error}
          </span>
        )}
      </div>
      <div className="flex shrink-0 items-center">{children}</div>
    </div>
  )
}

export function Switch({
  checked,
  onChange,
  labelledBy,
  describedBy,
  disabled = false,
}: {
  checked: boolean
  onChange: (checked: boolean) => void
  labelledBy: string
  describedBy?: string
  disabled?: boolean
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-labelledby={labelledBy}
      aria-describedby={describedBy}
      disabled={disabled}
      data-checked={checked || undefined}
      onClick={() => onChange(!checked)}
      className={`switch press ${FOCUS_RING}`}
    >
      <span className="switch-thumb" />
    </button>
  )
}

export function Segmented<T extends string>({
  value,
  options,
  onChange,
  labelledBy,
}: {
  value: T
  options: ReadonlyArray<{ value: T; label: string }>
  onChange: (value: T) => void
  labelledBy: string
}) {
  const index = Math.max(
    0,
    options.findIndex((option) => option.value === value),
  )
  const buttons = useRef<Array<HTMLButtonElement | null>>([])
  const choose = (at: number) => {
    const next = (at + options.length) % options.length
    onChange(options[next].value)
    buttons.current[next]?.focus()
  }
  const onKeyDown = (event: KeyboardEvent) => {
    if (event.key === 'ArrowRight' || event.key === 'ArrowDown') {
      event.preventDefault()
      choose(index + 1)
    } else if (event.key === 'ArrowLeft' || event.key === 'ArrowUp') {
      event.preventDefault()
      choose(index - 1)
    }
  }
  return (
    <div
      role="radiogroup"
      aria-labelledby={labelledBy}
      onKeyDown={onKeyDown}
      className="segmented squircle relative grid h-8 bg-chip p-0.5 [--r:9px]"
      style={{ gridTemplateColumns: `repeat(${options.length}, minmax(0, 1fr))` }}
    >
      <span
        aria-hidden="true"
        className="segmented-pill squircle absolute top-0.5 bottom-0.5 left-0.5 [--r:7px]"
        style={{ width: `calc((100% - 4px) / ${options.length})`, translate: `${index * 100}% 0` }}
      />
      {options.map((option, at) => (
        <button
          key={option.value}
          ref={(element) => {
            buttons.current[at] = element
          }}
          type="button"
          role="radio"
          aria-checked={at === index}
          tabIndex={at === index ? 0 : -1}
          onClick={() => onChange(option.value)}
          className={`squircle relative h-7 px-3 text-[13px] [--r:7px] ${at === index ? 'text-text' : 'text-muted hover:text-text'} ${FOCUS_RING}`}
        >
          {option.label}
        </button>
      ))}
    </div>
  )
}

const STEP_BUTTON = `press squircle grid size-7 place-items-center text-muted [--r:7px] enabled:hover:bg-selection enabled:hover:text-text disabled:opacity-50 ${FOCUS_RING}`

export function Stepper({
  value,
  min,
  max,
  onChange,
  labelledBy,
  describedBy,
}: {
  value: number
  min: number
  max: number
  onChange: (value: number) => void
  labelledBy: string
  describedBy?: string
}) {
  const [text, setText] = useState(String(value))
  const sent = useRef<number | null>(null)
  useEffect(() => {
    if (sent.current !== null && sent.current !== value) return
    sent.current = null
    setText(String(value))
  }, [value])
  const clamp = (next: number) => Math.min(max, Math.max(min, next))
  const draft = () => {
    const parsed = Number.parseInt(text, 10)
    return Number.isNaN(parsed) ? value : clamp(parsed)
  }
  const show = (next: number) => {
    setText(String(next))
    if (next === (sent.current ?? value)) return
    sent.current = next
    onChange(next)
  }
  const commit = () => show(draft())
  const by = (delta: number) => show(clamp(draft() + delta))
  const onKeyDown = (event: KeyboardEvent<HTMLInputElement>) => {
    if (event.key === 'Enter') {
      event.preventDefault()
      commit()
    } else if (event.key === 'ArrowUp' || event.key === 'ArrowDown') {
      event.preventDefault()
      by((event.key === 'ArrowUp' ? 1 : -1) * (event.shiftKey ? 10 : 1))
    }
  }
  return (
    <div className="control-box squircle flex h-8 items-center gap-0.5 px-0.5 [--r:9px]">
      <button
        type="button"
        aria-label="Fewer"
        tabIndex={-1}
        disabled={draft() <= min}
        onClick={(event) => by(event.shiftKey ? -10 : -1)}
        className={STEP_BUTTON}
      >
        <Icon name="minus" size={14} />
      </button>
      <input
        type="text"
        inputMode="numeric"
        role="spinbutton"
        aria-labelledby={labelledBy}
        aria-describedby={describedBy}
        aria-valuemin={min}
        aria-valuemax={max}
        aria-valuenow={value}
        value={text}
        onChange={(event) => setText(event.target.value.replace(/[^0-9]/g, '').slice(0, 3))}
        onBlur={commit}
        onKeyDown={onKeyDown}
        className="squircle h-7 w-12 bg-transparent text-center text-[13px] text-text tabular-nums outline-none [--r:7px] focus-visible:bg-selection"
      />
      <button
        type="button"
        aria-label="More"
        tabIndex={-1}
        disabled={draft() >= max}
        onClick={(event) => by(event.shiftKey ? 10 : 1)}
        className={STEP_BUTTON}
      >
        <Icon name="plus" size={14} />
      </button>
    </div>
  )
}

export function HotkeyField({
  hotkey,
  recording,
  onRecord,
  onHotkey,
  onReset,
  labelledBy,
  describedBy,
}: {
  hotkey: string
  recording: Recording
  onRecord: (on: boolean) => void
  onHotkey: (hotkey: string) => void
  onReset: () => void
  labelledBy: string
  describedBy?: string
}) {
  const listening = recording !== 'off'
  const onKeyDown = (event: KeyboardEvent<HTMLButtonElement>) => {
    if (!listening) return
    event.preventDefault()
    event.stopPropagation()
    if (event.repeat || recording !== 'on') return
    const read = readChord(event)
    if (read.kind === 'cancel') onRecord(false)
    else if (read.kind === 'reset') onReset()
    else if (read.kind === 'hotkey') onHotkey(read.hotkey)
  }
  return (
    <button
      type="button"
      aria-labelledby={labelledBy}
      aria-describedby={describedBy}
      aria-pressed={listening}
      onClick={() => onRecord(!listening)}
      onBlur={() => listening && onRecord(false)}
      onKeyDown={onKeyDown}
      onKeyUp={(event) => listening && event.preventDefault()}
      data-recording={listening || undefined}
      className={`hotkey-field control-box squircle flex h-8 min-w-42 items-center justify-center gap-1 px-2 text-[13px] [--r:9px] ${FOCUS_RING}`}
    >
      {listening ? (
        <span className="text-muted">Press a shortcut</span>
      ) : (
        hotkeyParts(hotkey).map((part, at) => <Keycap key={`${at}-${part}`}>{part}</Keycap>)
      )}
    </button>
  )
}

export function TextButton({
  children,
  onClick,
  disabled = false,
}: {
  children: ReactNode
  onClick: () => void
  disabled?: boolean
}) {
  return (
    <button
      type="button"
      disabled={disabled}
      onClick={onClick}
      className={`squircle press flex h-8 items-center bg-chip px-3 text-[13px] text-text [--r:11px] enabled:hover:bg-selection disabled:opacity-50 ${FOCUS_RING}`}
    >
      {children}
    </button>
  )
}

export function LinkButton({ children, onClick }: { children: ReactNode; onClick: () => void }) {
  return (
    <button
      type="button"
      onClick={onClick}
      className={`squircle text-[12px] text-muted underline-offset-2 [--r:4px] hover:text-text hover:underline ${FOCUS_RING}`}
    >
      {children}
    </button>
  )
}
