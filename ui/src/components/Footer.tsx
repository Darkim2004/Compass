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
    <svg viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor" strokeWidth="1.2" aria-hidden="true">
      <circle cx="8" cy="8" r="2.1" />
      <path d="M6.9 1.6h2.2l.35 1.7 1.2.7 1.65-.55 1.1 1.9-1.3 1.15v1.4l1.3 1.15-1.1 1.9-1.65-.55-1.2.7-.35 1.7H6.9l-.35-1.7-1.2-.7-1.65.55-1.1-1.9 1.3-1.15v-1.4L2.6 5.35l1.1-1.9 1.65.55 1.2-.7z" strokeLinejoin="round" />
    </svg>
  )
}

export const Footer = memo(function Footer({ warning, onSettings }: FooterProps) {
  return (
    <div className="footer-surface flex h-footer shrink-0 items-center gap-3 pr-4 pl-2">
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
