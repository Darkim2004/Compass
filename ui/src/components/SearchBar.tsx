import type { Ref } from 'react'
import compassIcon from '../assets/compass.svg?raw'

interface SearchBarProps {
  value: string
  onChange: (value: string) => void
  /** The id of the selected row, for screen readers. */
  activeDescendant: string | undefined
  /** The id of the list the input controls, when it is shown. */
  controls: string | undefined
  ref?: Ref<HTMLInputElement>
}

export function SearchBar({ value, onChange, activeDescendant, controls, ref }: SearchBarProps) {
  return (
    <div className="flex h-bar shrink-0 items-center gap-3 px-[18px]">
      {/* Inlined so the icon follows currentColor. */}
      <span
        aria-hidden="true"
        className="size-6 shrink-0 text-muted [&>svg]:size-full"
        dangerouslySetInnerHTML={{ __html: compassIcon }}
      />
      <input
        id="compass-input"
        ref={ref}
        value={value}
        onChange={(e) => onChange(e.target.value)}
        placeholder="Search files and apps"
        role="combobox"
        aria-expanded={controls !== undefined}
        aria-controls={controls}
        aria-activedescendant={activeDescendant}
        aria-autocomplete="list"
        spellCheck={false}
        autoComplete="off"
        autoFocus
        className="min-w-0 flex-1 border-0 bg-transparent font-display text-[20px] text-text outline-none select-text placeholder:text-faint"
      />
    </div>
  )
}
