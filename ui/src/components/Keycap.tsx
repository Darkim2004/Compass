const GLYPHS: Readonly<Record<string, { label: string; path: string }>> = {
  '↵': { label: 'Enter', path: 'M9.5 2.5V6A1.5 1.5 0 0 1 8 7.5H2.5M4.5 5.5l-2 2 2 2' },
  '⇧': { label: 'Shift', path: 'M6 2.5 2.5 6.25h2V9.5h3V6.25h2Z' },
}

export function Keycap({ children, taken = false }: { children: string; taken?: boolean }) {
  const glyph = GLYPHS[children]
  return (
    <kbd
      className={`squircle inline-flex h-5 min-w-5 items-center justify-center bg-chip font-sans text-[12px] leading-none [--r:5px] ${taken ? 'text-error' : 'text-muted'} ${glyph === undefined ? 'px-1.5' : 'px-1'}`}
    >
      {glyph === undefined ? (
        <span className="[text-box:trim-both_cap_alphabetic]">{children}</span>
      ) : (
        <svg
          viewBox="0 0 12 12"
          width="12"
          height="12"
          fill="none"
          stroke="currentColor"
          strokeWidth="1.25"
          strokeLinecap="round"
          strokeLinejoin="round"
          role="img"
          aria-label={glyph.label}
        >
          <path d={glyph.path} />
        </svg>
      )}
    </kbd>
  )
}
