import type { Ref } from 'react'
import compassIcon from '../assets/compass.svg?raw'

interface SearchBarProps {
  value: string
  onChange: (value: string, caret: number | null) => void
  /** The finished flags, drawn as chips before the input (issue #61). */
  chips: readonly string[]
  onRemoveChip: (index: number) => void
  /** The rest of the word being typed, drawn faint after the text (issue #62). */
  ghost: string | null
  /** The id of the selected row, for screen readers. */
  activeDescendant: string | undefined
  /** The id of the list the input controls, when it is shown. */
  controls: string | undefined
  ref?: Ref<HTMLInputElement>
}

/** A chip's name (`:type`) and value (`pdf`), as the parser wrote it. */
function splitChip(chip: string): { name: string; value: string } {
  const space = chip.indexOf(' ')
  return space < 0 ? { name: chip, value: '' } : { name: chip.slice(0, space), value: chip.slice(space + 1) }
}

export function SearchBar({
  value,
  onChange,
  chips,
  onRemoveChip,
  ghost,
  activeDescendant,
  controls,
  ref,
}: SearchBarProps) {
  return (
    // The icon's centre and the text's start line up with the rows' icon and name (30px and 52px).
    <div className="flex h-bar shrink-0 items-center gap-2.5 px-[18px]">
      {/* Inlined so the icon follows currentColor. */}
      <span
        aria-hidden="true"
        className="size-6 shrink-0 text-muted [&>svg]:size-full"
        dangerouslySetInnerHTML={{ __html: compassIcon }}
      />
      {chips.length > 0 && (
        // A row of its own before the input: spans drawn over an input lose
        // the caret's place once they have padding.
        <div className="chip-row flex max-w-[60%] shrink-0 items-center gap-1.5 overflow-x-auto">
          {chips.map((chip, index) => {
            const { name, value: chipValue } = splitChip(chip)
            return (
              <span
                key={`${index}:${chip}`}
                className="squircle flex h-chip shrink-0 items-center gap-1 bg-chip pr-1 pl-2.5 text-[14px] [--r:7px]"
              >
                {/* Trimmed to the capitals, so the text and the ✕ are centred on the same line. */}
                <span className="text-muted [text-box:trim-both_cap_alphabetic]">{name}</span>
                {chipValue !== '' && <span className="text-text [text-box:trim-both_cap_alphabetic]">{chipValue}</span>}
                <button
                  type="button"
                  tabIndex={-1}
                  aria-label={`Remove ${chip}`}
                  title={`Remove ${chip}`}
                  onMouseDown={(event) => event.preventDefault()}
                  onClick={() => onRemoveChip(index)}
                  className="squircle grid size-5 place-items-center text-faint [--r:5px] hover:bg-selection hover:text-text"
                >
                  <svg viewBox="0 0 10 10" width="10" height="10" stroke="currentColor" strokeWidth="1.5" aria-hidden="true">
                    <path d="M1.75 1.75l6.5 6.5M8.25 1.75l-6.5 6.5" strokeLinecap="round" />
                  </svg>
                </button>
              </span>
            )
          })}
        </div>
      )}
      <div className="relative min-w-0 flex-1">
        {ghost !== null && (
          // Same font and box as the input: the typed text, invisible, then
          // the completion in faint.
          <div
            aria-hidden="true"
            className="pointer-events-none absolute inset-0 overflow-hidden font-display text-[20px] whitespace-pre"
          >
            <span className="invisible">{value}</span>
            <span className="text-faint">{ghost}</span>
          </div>
        )}
        <input
          id="compass-input"
          ref={ref}
          value={value}
          onChange={(e) => onChange(e.target.value, e.target.selectionStart)}
          // A caret moved without typing: the ghost shows only at the end.
          onSelect={(e) => onChange(e.currentTarget.value, e.currentTarget.selectionStart)}
          placeholder={chips.length > 0 ? '' : 'Search files and apps'}
          role="combobox"
          aria-expanded={controls !== undefined}
          aria-controls={controls}
          aria-activedescendant={activeDescendant}
          aria-autocomplete="list"
          spellCheck={false}
          autoComplete="off"
          autoFocus
          className="relative w-full border-0 bg-transparent font-display text-[20px] text-text outline-none select-text placeholder:text-faint"
        />
      </div>
    </div>
  )
}
