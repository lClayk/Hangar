// Gate glyph from the app's brand assets, without the icon tile.
export function Logo({ className = "text-[21px]" }: { className?: string }) {
  return (
    <span className={`flex items-center gap-[0.4em] font-[620] tracking-[-0.04em] text-white ${className}`}>
      <svg viewBox="1 5 14 7" className="w-[1.45em]" fill="currentColor" aria-hidden>
        <path d="M1 12V9c2-2.5 4.5-4 7-4s5 1.5 7 4v3h-2V8.5H3V12Z" />
      </svg>
      Hangar
    </span>
  );
}
