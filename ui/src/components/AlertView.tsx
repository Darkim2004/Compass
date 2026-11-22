import { Keycap } from './Keycap'

interface AlertViewProps {
  /** The fatal condition's code (§8.1), which picks the sentence; never its message. */
  code: string | null
  /** The service's own words, for the tooltip. */
  message: string | null
  onRetry: () => void
}

/** What went wrong and what to do about it, by code (issue #69). */
function sentence(code: string | null): string {
  switch (code) {
    case 'service.not_running':
      return "The Compass service isn't running. Start it with compass service start as administrator, then retry."
    case 'service.not_responding':
      return "The Compass service isn't responding. Retry in a moment."
    case 'service.refused':
      return "Compass doesn't trust the connection to its service."
    default:
      return "Compass couldn't connect to its service. Retry in a moment."
  }
}

// A plug pulled out of its socket, drawn rather than taken from an icon
// font: drawn upright (socket and cable above, plug and cable below, a gap
// between) and turned 45° about the centre, which keeps it centred in the box.
function UnplugIcon() {
  return (
    <svg
      viewBox="0 0 24 24"
      width="28"
      height="28"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.75"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <g transform="rotate(45 12 12)">
        <path d="M12 -2V3" />
        <path d="M8 8V5.5A2.5 2.5 0 0 1 10.5 3h3A2.5 2.5 0 0 1 16 5.5V8Z" />
        <path d="M10.5 16v-3M13.5 16v-3" />
        <path d="M8 16h8v2.5a2.5 2.5 0 0 1-2.5 2.5h-3A2.5 2.5 0 0 1 8 18.5Z" />
        <path d="M12 21v5" />
      </g>
    </svg>
  )
}

/**
 * The fatal screen (issue #21): the service cannot be reached, whatever is
 * typed. It replaces the results and the footer; Enter or the button
 * retries at once, and the page keeps retrying every second meanwhile.
 */
export function AlertView({ code, message, onRetry }: AlertViewProps) {
  return (
    <div role="alert" className="flex h-alert shrink-0 flex-col items-center justify-center px-6 text-center">
      <div
        aria-hidden="true"
        className="grid size-14 place-items-center rounded-full border border-edge bg-(--alert-badge) text-error"
      >
        <UnplugIcon />
      </div>
      <div className="mt-3 text-[15px] font-semibold text-text">Search unavailable</div>
      {/* Up to two lines rather than cut, and selectable to copy the command. */}
      <div className="mt-1 max-w-[460px] text-[13px] text-balance text-muted select-text" title={message ?? undefined}>
        {sentence(code)}
      </div>
      <button
        type="button"
        tabIndex={-1}
        onClick={onRetry}
        className="squircle press mt-4 flex h-8 items-center gap-2 bg-chip pr-1.5 pl-3 text-[13px] text-text [--r:11px] hover:bg-selection"
      >
        Retry
        <Keycap>↵</Keycap>
      </button>
    </div>
  )
}
