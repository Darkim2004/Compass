import { memo } from 'react'
import type { Notice } from '../search'

// Each is a circle around its mark, 16 px, centred on the column of the
// rows' icons; the stroke matches the 13 px text beside it.
function NoticeIcon({ kind }: { kind: Notice['kind'] }) {
  return (
    <svg viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor" strokeWidth="1.5" aria-hidden="true">
      <circle cx="8" cy="8" r="6.25" />
      {kind === 'error' ? (
        <>
          <path d="M8 4.75v3.75" strokeLinecap="round" />
          <circle cx="8" cy="11" r="0.9" fill="currentColor" stroke="none" />
        </>
      ) : (
        <>
          <path d="M8 7.5v3.75" strokeLinecap="round" />
          <circle cx="8" cy="5" r="0.9" fill="currentColor" stroke="none" />
        </>
      )}
    </svg>
  )
}

const TONE: Record<Notice['kind'], string> = {
  error: 'border-(--error-border) bg-(--error-surface) text-error',
  info: 'border-(--info-border) bg-(--info-surface) text-info',
}

/**
 * The messages above the results (issue #21): errors, then info notes, each
 * a compact tinted card with the rows' margins and corner, and no hover:
 * not options of the list, so the arrows and Enter pass them by. A long
 * message wraps rather than being cut, and can be selected to copy. They
 * carry no live role: App's status region announces them.
 */
export const Notices = memo(function Notices({ notices }: { notices: readonly Notice[] }) {
  if (notices.length === 0) return null
  return (
    <div data-notices="" className="flex shrink-0 flex-col gap-1 px-2 pt-2">
      {notices.map((notice, index) => (
        <div
          key={`${index}:${notice.kind}:${notice.message}`}
          // 11 px inside the 1 px border: the icon and the text keep the rows'
          // columns (icon centre at 30 px, text at 52 px). One line is 32 px.
          className={`squircle flex min-h-8 cursor-default items-start gap-3 border py-[5px] pr-3 pl-[11px] text-[13px] [--r:8px] ${TONE[notice.kind]}`}
        >
          {/* 20 px wide like a row's icon, centred on the first line. */}
          <span className="grid h-5 w-5 shrink-0 place-items-center">
            <NoticeIcon kind={notice.kind} />
          </span>
          <span className="min-w-0 select-text [overflow-wrap:anywhere]">{notice.message}</span>
        </div>
      ))}
    </div>
  )
})

/** Which query stale rows answer: the caption above them, and the list's name. */
export function staleCaption(text: string): string {
  return `Results for “${text.trim()}”`
}

/** Above stale rows: which query they answer. Wraps rather than being cut. */
export function StaleCaption({ text }: { text: string }) {
  return (
    <div className="mx-2 shrink-0 px-3 pt-2 pb-1 text-[12px] text-muted [overflow-wrap:anywhere]">
      {staleCaption(text)}
    </div>
  )
}
