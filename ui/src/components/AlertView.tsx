import { ariaShortcut, keycaps } from '../settings'
import type { WindowKey } from '../types'
import { GearButton, UpdateButton } from './Footer'
import { Keycap } from './Keycap'

interface AlertViewProps {
  code: string | null
  message: string | null
  onRetry: () => void
  onSettings: () => void
  update: string | null
  onUpdate: () => void
  openKey: WindowKey | null
}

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

export function AlertView({ code, message, onRetry, onSettings, update, onUpdate, openKey }: AlertViewProps) {
  return (
    <div className="relative flex h-alert shrink-0 flex-col">
      <AlertBody code={code} message={message} onRetry={onRetry} openKey={openKey} />
      <div className="absolute bottom-1.5 left-4 flex items-center gap-0.5">
        <GearButton onClick={onSettings} />
        <UpdateButton update={update} onClick={onUpdate} />
      </div>
    </div>
  )
}

function AlertBody({ code, message, onRetry, openKey }: Pick<AlertViewProps, 'code' | 'message' | 'onRetry' | 'openKey'>) {
  return (
    <div role="alert" className="flex min-h-0 flex-1 flex-col items-center justify-center px-6 text-center">
      <div
        aria-hidden="true"
        className="grid size-14 place-items-center rounded-full border border-edge bg-(--alert-badge) text-error"
      >
        <UnplugIcon />
      </div>
      <div className="mt-3 text-[15px] font-semibold text-text">Search unavailable</div>
      <div className="mt-1 max-w-[460px] text-[13px] text-balance text-muted select-text" title={message ?? undefined}>
        {sentence(code)}
      </div>
      <button
        type="button"
        tabIndex={-1}
        onClick={onRetry}
        aria-keyshortcuts={openKey === null ? undefined : ariaShortcut(openKey.text)}
        className={`squircle press mt-4 flex h-8 items-center gap-2 bg-chip text-[13px] text-text [--r:11px] hover:bg-selection ${openKey === null ? 'px-3' : 'pr-1.5 pl-3'}`}
      >
        Retry
        {openKey !== null && (
          <span className="flex items-center gap-0.5">
            {keycaps(openKey.text).map((cap, at) => (
              <Keycap key={`${at}-${cap}`} taken={openKey.taken !== null}>
                {cap}
              </Keycap>
            ))}
          </span>
        )}
      </button>
    </div>
  )
}
