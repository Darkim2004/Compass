import { memo } from 'react'
import type { Notice } from '../search'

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

export const Notices = memo(function Notices({ notices }: { notices: readonly Notice[] }) {
  if (notices.length === 0) return null
  return (
    <div data-notices="" className="flex shrink-0 flex-col gap-1 px-2 pt-2">
      {notices.map((notice, index) => (
        <div
          key={`${index}:${notice.kind}:${notice.message}`}
          className={`squircle flex min-h-8 cursor-default items-start gap-3 border py-[5px] pr-3 pl-[11px] text-[13px] [--r:8px] ${TONE[notice.kind]}`}
        >
          <span className="grid h-5 w-5 shrink-0 place-items-center">
            <NoticeIcon kind={notice.kind} />
          </span>
          <span className="min-w-0 select-text [overflow-wrap:anywhere]">{notice.message}</span>
        </div>
      ))}
    </div>
  )
})

export function staleCaption(text: string): string {
  return `Results for “${text.trim()}”`
}

export function StaleCaption({ text }: { text: string }) {
  return (
    <div className="mx-2 shrink-0 px-3 pt-2 pb-1 text-[12px] text-muted [overflow-wrap:anywhere]">
      {staleCaption(text)}
    </div>
  )
}
