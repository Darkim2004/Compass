import { memo } from 'react'
import { Icon } from './icons'
import { Keycap } from './Keycap'

type Action = 'open' | 'reveal' | 'copyPath'

interface FooterProps {
  onSettings: () => void
  update: string | null
  onUpdate: () => void
  actions: Readonly<Record<Action, () => void>>
  canAct: boolean
}

const BUTTON = 'press squircle h-7 shrink-0 [--r:6px] enabled:hover:bg-selection enabled:hover:text-text'

const HINTS: ReadonlyArray<{ action: Action; label: string; keys: readonly string[]; shortcut: string }> = [
  { action: 'open', label: 'Open', keys: ['↵'], shortcut: 'Enter' },
  { action: 'reveal', label: 'Open folder', keys: ['Ctrl', '↵'], shortcut: 'Control+Enter' },
  { action: 'copyPath', label: 'Copy path', keys: ['Ctrl', '⇧', 'C'], shortcut: 'Control+Shift+C' },
]

export function GearButton({ onClick }: { onClick: () => void }) {
  return (
    <button
      type="button"
      tabIndex={-1}
      aria-label="Settings"
      title="Settings"
      onClick={onClick}
      className={`${BUTTON} gear-button grid size-7 place-items-center text-muted`}
    >
      <Icon name="settings" className="gear-icon" />
    </button>
  )
}

export function UpdateButton({ update, onClick }: { update: string | null; onClick: () => void }) {
  if (update === null) return null
  return (
    <button
      type="button"
      tabIndex={-1}
      aria-label={update}
      title={update}
      onClick={onClick}
      className={`${BUTTON} update-button grid size-7 place-items-center text-muted`}
    >
      <Icon name="download" />
    </button>
  )
}

export const Footer = memo(function Footer({ onSettings, update, onUpdate, actions, canAct }: FooterProps) {
  return (
    <div className="footer-surface flex h-footer shrink-0 items-center gap-2 pr-3 pl-4">
      <span className="flex items-center gap-0.5">
        <GearButton onClick={onSettings} />
        <UpdateButton update={update} onClick={onUpdate} />
      </span>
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
