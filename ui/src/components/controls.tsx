import { useEffect, useRef, useState } from 'react'
import type { KeyboardEvent, ReactNode } from 'react'
import { chordOf } from '../keyPress'
import { hotkeyParts, lifted, pressed, readChord, startRelease } from '../settings'
import type { Feedback, Recording, Release, Tone } from '../settings'
import { Icon } from './icons'
import type { IconName } from './icons'
import { Keycap } from './Keycap'

export const FOCUS_RING = 'focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-(--selection-edge)'

const TONES: Readonly<Record<Tone, { icon: IconName; text: string; mark: string }>> = {
  success: { icon: 'circleCheck', text: 'text-text', mark: 'text-muted' },
  info: { icon: 'info', text: 'text-text', mark: 'text-muted' },
  warning: { icon: 'triangleAlert', text: 'text-warning', mark: 'text-warning' },
  error: { icon: 'circleAlert', text: 'text-error', mark: 'text-error' },
}

const ALERTING: ReadonlySet<Tone> = new Set(['warning', 'error'])

export function FeedbackLines({ feedback }: { feedback: readonly Feedback[] }) {
  const ordered = [...feedback].sort((left, right) => rank(left.tone) - rank(right.tone))
  return ordered.map(({ tone, message }, index) => (
    <span
      key={`${index}:${tone}:${message}`}
      role={ALERTING.has(tone) ? 'alert' : 'status'}
      className={`feedback-line flex items-start gap-1.5 text-[12px] ${TONES[tone].text}`}
    >
      <Icon name={TONES[tone].icon} size={14} className={`mt-[3px] shrink-0 ${TONES[tone].mark}`} />
      <span className="min-w-0 select-text [overflow-wrap:anywhere]">{message}</span>
    </span>
  ))
}

function rank(tone: Tone): number {
  return ['error', 'warning', 'info', 'success'].indexOf(tone)
}

export function ProgressBar({ percent, labelledBy }: { percent: number | null; labelledBy: string }) {
  return (
    <span
      role="progressbar"
      aria-labelledby={labelledBy}
      aria-valuemin={0}
      aria-valuemax={100}
      aria-valuenow={percent ?? undefined}
      className="progress-track mt-1 block h-0.5 overflow-hidden rounded-full"
    >
      <span
        className={`progress-fill block h-full rounded-full ${percent === null ? 'progress-unknown' : ''}`}
        style={percent === null ? undefined : { width: `${percent}%` }}
      />
    </span>
  )
}

export function SettingRow({
  label,
  description,
  feedback = [],
  progress,
  children,
  id,
}: {
  label: string
  description?: string | null
  feedback?: readonly Feedback[]
  progress?: number | null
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
        <FeedbackLines feedback={feedback} />
        {progress !== undefined && <ProgressBar percent={progress} labelledBy={`${id}-label`} />}
      </div>
      <div className="flex shrink-0 items-center">{children}</div>
    </div>
  )
}

export function Spinner() {
  return <span aria-hidden="true" className="spinner" />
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
  onRemove,
  onOrphan,
  labelledBy,
  describedBy,
  bare = false,
}: {
  hotkey: string
  recording: Recording
  onRecord: (on: boolean) => void
  onHotkey: (hotkey: string) => void
  onReset: () => void
  onRemove?: () => void
  onOrphan: (hotkey: string, virtualKey: number) => void
  labelledBy: string
  describedBy?: string
  bare?: boolean
}) {
  const listening = recording !== 'off'
  const release = useRef<Release>(startRelease())
  useEffect(() => {
    if (listening) release.current = startRelease()
  }, [listening])
  const onKeyDown = (event: KeyboardEvent<HTMLButtonElement>) => {
    if (!listening) return
    event.preventDefault()
    event.stopPropagation()
    const chord = chordOf(event)
    release.current = pressed(release.current, chord)
    if (event.repeat || recording !== 'on') return
    const read = readChord(chord, bare)
    if (read.kind === 'cancel') onRecord(false)
    else if (read.kind === 'reset') onReset()
    else if (read.kind === 'remove') onRemove?.()
    else if (read.kind === 'hotkey') onHotkey(read.hotkey)
  }
  const onKeyUp = (event: KeyboardEvent<HTMLButtonElement>) => {
    if (!listening) return
    event.preventDefault()
    const { release: next, orphan } = lifted(release.current, chordOf(event), bare)
    release.current = next
    if (orphan !== null) onOrphan(orphan.hotkey, orphan.virtualKey)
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
      onKeyUp={onKeyUp}
      data-recording={listening || undefined}
      className={`hotkey-field control-box squircle flex h-8 min-w-42 items-center justify-center gap-1 px-2 text-[13px] [--r:9px] ${FOCUS_RING}`}
    >
      {listening ? (
        <span className="text-muted">Press a shortcut</span>
      ) : hotkey === '' ? (
        <span className="text-muted">None</span>
      ) : (
        hotkeyParts(hotkey).map((part, at) => <Keycap key={`${at}-${part}`}>{part}</Keycap>)
      )}
    </button>
  )
}

const BUTTON_TONES = {
  plain: 'bg-chip text-text enabled:hover:bg-selection',
  danger: 'border border-(--error-border) bg-(--error-surface) text-error enabled:hover:bg-(--error-surface-strong)',
} as const

export function TextButton({
  children,
  onClick,
  disabled = false,
  busy = null,
  tone = 'plain',
  describedBy,
}: {
  children: ReactNode
  onClick: () => void
  disabled?: boolean
  busy?: string | null
  tone?: keyof typeof BUTTON_TONES
  describedBy?: string
}) {
  const waiting = busy !== null
  return (
    <button
      type="button"
      disabled={disabled}
      aria-disabled={waiting || undefined}
      aria-busy={waiting || undefined}
      aria-describedby={describedBy}
      onClick={() => {
        if (!waiting) onClick()
      }}
      className={`squircle press relative grid h-8 place-items-center px-3 text-[13px] [--r:11px] disabled:opacity-50 ${BUTTON_TONES[tone]} ${FOCUS_RING}`}
    >
      <span className={`col-start-1 row-start-1 ${waiting ? 'invisible' : ''}`}>{children}</span>
      {waiting && (
        <span className="col-start-1 row-start-1 grid place-items-center">
          <Spinner />
          <span className="sr-only">{busy}</span>
        </span>
      )}
    </button>
  )
}

export function LinkButton({ children, onClick, id }: { children: ReactNode; onClick: () => void; id?: string }) {
  return (
    <button
      id={id}
      type="button"
      onClick={onClick}
      className={`squircle text-[12px] text-muted underline-offset-2 [--r:4px] hover:text-text hover:underline ${FOCUS_RING}`}
    >
      {children}
    </button>
  )
}
