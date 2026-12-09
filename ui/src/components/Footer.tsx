import { memo } from 'react'
import { Keycap } from './Keycap'

type Action = 'open' | 'reveal' | 'copyPath'

interface FooterProps {
  onSettings: () => void
  actions: Readonly<Record<Action, () => void>>
  canAct: boolean
}

const BUTTON = 'press squircle h-7 shrink-0 [--r:6px] enabled:hover:bg-selection enabled:hover:text-text'

const HINTS: ReadonlyArray<{ action: Action; label: string; keys: readonly string[]; shortcut: string }> = [
  { action: 'open', label: 'Open', keys: ['↵'], shortcut: 'Enter' },
  { action: 'reveal', label: 'Open folder', keys: ['Ctrl', '↵'], shortcut: 'Control+Enter' },
  { action: 'copyPath', label: 'Copy path', keys: ['Ctrl', '⇧', 'C'], shortcut: 'Control+Shift+C' },
]

function Gear() {
  return (
    <svg viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor" strokeWidth="1.5" aria-hidden="true">
      <circle cx="8" cy="8" r="2.5" />
      <path
        d="M6.68 1.28H9.32L9.74 3.32 11.18 4.16 13.16 3.5 14.48 5.78 12.92 7.16V8.84L14.48 10.22 13.16 12.5 11.18 11.84 9.74 12.68 9.32 14.72H6.68L6.26 12.68 4.82 11.84 2.84 12.5 1.52 10.22 3.08 8.84V7.16L1.52 5.78 2.84 3.5 4.82 4.16 6.26 3.32Z"
        strokeLinejoin="round"
      />
    </svg>
  )
}

export const Footer = memo(function Footer({ onSettings, actions, canAct }: FooterProps) {
  return (
    <div className="footer-surface flex h-footer shrink-0 items-center gap-2 pr-3 pl-4">
      <button
        type="button"
        tabIndex={-1}
        aria-label="Open settings file"
        title="Open settings file"
        onClick={onSettings}
        className={`${BUTTON} grid size-7 place-items-center text-muted`}
      >
        <Gear />
      </button>
      <span className="flex-1" />
      <div className="flex shrink-0 items-center text-[12px] text-muted">
        {HINTS.map(({ action, label, keys, shortcut }) => (
          <button
            key={action}
            type="button"
            tabIndex={-1}
            disabled={!canAct}
            aria-label={label}
            aria-keyshortcuts={shortcut}
            onClick={actions[action]}
            className={`${BUTTON} footer-action flex items-center gap-1.5 px-2`}
          >
            {label}
            <span className="flex items-center gap-0.5">
              {keys.map((key) => (
                <Keycap key={key}>{key}</Keycap>
              ))}
            </span>
          </button>
        ))}
      </div>
    </div>
  )
})
