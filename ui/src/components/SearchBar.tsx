import type { Ref } from 'react'
import compassIcon from '../assets/compass.svg?raw'

interface SearchBarProps {
  value: string
  onChange: (value: string) => void
  ref?: Ref<HTMLInputElement>
}

export function SearchBar({ value, onChange, ref }: SearchBarProps) {
  return (
    <div className="flex h-bar items-center gap-3 px-[18px]">
      {/* Inlined so the icon follows currentColor. */}
      <span
        aria-hidden="true"
        className="size-6 shrink-0 text-muted [&>svg]:size-full"
        dangerouslySetInnerHTML={{ __html: compassIcon }}
      />
      <input
        ref={ref}
        value={value}
        onChange={(e) => onChange(e.target.value)}
        placeholder="Search files and apps"
        spellCheck={false}
        autoComplete="off"
        autoFocus
        className="min-w-0 flex-1 border-0 bg-transparent font-display text-[20px] text-text outline-none placeholder:text-faint"
      />
    </div>
  )
}
