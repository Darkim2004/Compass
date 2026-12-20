import { memo } from 'react'
import { ariaShortcut, keycaps, windowKey } from '../settings'
import type { KeyField } from '../settings'
import type { WindowKeys } from '../types'
import { FooterSnow, Snowman } from './Festive'
import { Icon } from './icons'
import { Keycap } from './Keycap'

type Action = 'open' | 'reveal' | 'copyPath'

interface FooterProps {
  onSettings: () => void
  update: string | null
  onUpdate: () => void
  actions: Readonly<Record<Action, () => void>>
  canAct: boolean
  keys: WindowKeys | null
}

const BUTTON = 'press squircle h-7 [--r:6px] enabled:hover:bg-selection enabled:hover:text-text'

const HINTS: ReadonlyArray<{ action: Action; label: string; field: KeyField }> = [
  { action: 'open', label: 'Open', field: 'open_key' },
  { action: 'reveal', label: 'Open folder', field: 'open_folder_key' },
  { action: 'copyPath', label: 'Copy path', field: 'copy_path_key' },
]

export function GearButton({ onClick }: { onClick: () => void }) {
  return (
    <button
      type="button"
      tabIndex={-1}
      aria-label="Settings"
      title="Settings"
      onClick={onClick}
      className={`${BUTTON} gear-button grid size-7 shrink-0 place-items-center text-muted`}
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
      className={`${BUTTON} update-button grid size-7 shrink-0 place-items-center text-muted`}
    >
      <Icon name="download" />
    </button>
  )
}

export const Footer = memo(function Footer({ onSettings, update, onUpdate, actions, canAct, keys }: FooterProps) {
  return (
    <div className="footer-surface relative flex h-footer shrink-0 items-center gap-2 pr-3 pl-4">
      <FooterSnow />
      <span className="flex shrink-0 items-center gap-0.5">
        <GearButton onClick={onSettings} />
        <UpdateButton update={update} onClick={onUpdate} />
      </span>
      <span className="snowman-room relative flex-1 self-stretch">
        <Snowman />
      </span>
      <div className="flex min-w-0 items-center text-[12px] text-muted">
        {HINTS.map(({ action, label, field }) => {
          const key = windowKey(keys, field)
          const taken = key?.taken ?? null
          return (
            <button
              key={action}
              type="button"
              tabIndex={-1}
              disabled={!canAct}
              aria-label={label}
              aria-keyshortcuts={key === null ? undefined : ariaShortcut(key.text)}
              aria-describedby={taken === null ? undefined : `${field}-taken`}
              onClick={actions[action]}
              className={`${BUTTON} footer-action flex min-w-0 items-center gap-1.5 px-2`}
            >
              <span className="min-w-0 truncate">{label}</span>
              {key !== null && (
                <span className="flex shrink-0 items-center gap-0.5">
                  {keycaps(key.text).map((cap, at) => (
                    <Keycap key={`${at}-${cap}`} taken={taken !== null}>
                      {cap}
                    </Keycap>
                  ))}
                </span>
              )}
              {taken !== null && (
                <span id={`${field}-taken`} className="sr-only">
                  {taken}
                </span>
              )}
            </button>
          )
        })}
      </div>
    </div>
  )
})
