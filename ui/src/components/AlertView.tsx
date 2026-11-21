import { Keycap } from './Keycap'

interface AlertViewProps {
  /** The fatal condition's code (§8.1), which picks the sentence; never its message. */
  code: string | null
  /** The service's own words, for the tooltip. */
  message: string | null
  onRetry: () => void
}

function sentence(code: string | null): string {
  switch (code) {
    case 'service.not_responding':
      return 'The search service is not responding.'
    case 'service.refused':
      return "Compass doesn't trust the search service's connection."
    default:
      return "Compass couldn't connect to the search service."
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
      <div className="mt-1 max-w-full truncate text-[13px] text-muted" title={message ?? undefined}>
        {sentence(code)}
      </div>
      <button
        type="button"
        tabIndex={-1}
        onClick={onRetry}
        className="squircle mt-4 flex h-8 items-center gap-2 bg-chip pr-1.5 pl-3 text-[13px] text-text [--r:8px] hover:bg-selection"
      >
        Retry
        <Keycap>↵</Keycap>
      </button>
    </div>
  )
}
