export function Keycap({ children }: { children: string }) {
  return (
    <kbd className="squircle inline-flex h-5 min-w-5 items-center justify-center bg-chip px-1.5 font-sans text-[11px] leading-none text-muted [--r:5px]">
      {children}
    </kbd>
  )
}
