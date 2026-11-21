import { memo } from 'react'
import { Keycap } from './Keycap'

interface FooterProps {
  /**
   * The first warning of an incomplete reply, or else the first note about
   * the typed flags, with all of them for the tooltip.
   */
  warning: { first: string; all: readonly string[] } | null
  onSettings: () => void
}

const HINTS: ReadonlyArray<{ label: string; keys: readonly string[] }> = [
  { label: 'Open', keys: ['↵'] },
  { label: 'Open folder', keys: ['Ctrl', '↵'] },
  { label: 'Copy path', keys: ['Ctrl', '⇧', 'C'] },
]

function Gear() {
  return (
    // Six teeth around the hub, both centred on (8, 8).
    <svg viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor" strokeWidth="1.5" aria-hidden="true">
      <circle cx="8" cy="8" r="2.5" />
      <path
        d="M6.68 1.28H9.32L9.74 3.32 11.18 4.16 13.16 3.5 14.48 5.78 12.92 7.16V8.84L14.48 10.22 13.16 12.5 11.18 11.84 9.74 12.68 9.32 14.72H6.68L6.26 12.68 4.82 11.84 2.84 12.5 1.52 10.22 3.08 8.84V7.16L1.52 5.78 2.84 3.5 4.82 4.16 6.26 3.32Z"
        strokeLinejoin="round"
      />
    </svg>
  )
}

export const Footer = memo(function Footer({ warning, onSettings }: FooterProps) {
  return (
    // The gear's centre is on the column of the bar's and the rows' icons (30px
    // from the left), the note starts where the rows' names do (52px) and the
    // hints end where their type labels do (20px from the right).
    <div className="footer-surface flex h-footer shrink-0 items-center gap-2 pr-5 pl-4">
      <button
        type="button"
        tabIndex={-1}
        aria-label="Settings"
        title="Settings"
        onClick={onSettings}
        className="squircle grid size-7 shrink-0 place-items-center text-muted [--r:6px] hover:bg-selection hover:text-text"
      >
        <Gear />
      </button>
      <span className="min-w-0 flex-1 truncate text-[12px] text-muted" title={warning?.all.join('\n') || undefined}>
        {warning?.first}
      </span>
      <div className="flex shrink-0 items-center gap-4 text-[12px] text-muted">
        {HINTS.map(({ label, keys }) => (
          <span key={label} className="flex items-center gap-1.5">
            {label}
            <span className="flex items-center gap-0.5">
              {keys.map((key) => (
                <Keycap key={key}>{key}</Keycap>
              ))}
            </span>
          </span>
        ))}
      </div>
    </div>
  )
})
