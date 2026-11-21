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
 * not options of the list, so the arrows and Enter pass them by. Each
 * truncates; its tooltip has the whole text.
 */
export const Notices = memo(function Notices({ notices }: { notices: readonly Notice[] }) {
  if (notices.length === 0) return null
  return (
    <div className="flex shrink-0 flex-col gap-1 px-2 pt-2">
      {notices.map((notice, index) => (
        <div
          key={`${index}:${notice.kind}:${notice.message}`}
          role={notice.kind === 'error' ? 'alert' : 'status'}
          title={notice.message}
          // 11 px inside the 1 px border: the icon and the text keep the rows'
          // columns (icon centre at 30 px, text at 52 px).
          className={`squircle flex h-8 cursor-default items-center gap-3 border pr-3 pl-[11px] text-[13px] [--r:8px] ${TONE[notice.kind]}`}
        >
          {/* 20 px wide like a row's icon. */}
          <span className="grid w-5 shrink-0 place-items-center">
            <NoticeIcon kind={notice.kind} />
          </span>
          <span className="truncate">{notice.message}</span>
        </div>
      ))}
    </div>
  )
})

/** Above stale rows: which query they answer. */
export function StaleCaption({ text }: { text: string }) {
  const caption = `Results for “${text.trim()}”`
  return (
    <div title={caption} className="mx-2 flex h-7 shrink-0 items-end px-3 text-[12px] text-muted">
      <span className="truncate">{caption}</span>
    </div>
  )
}
