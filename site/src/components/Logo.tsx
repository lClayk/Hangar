// The Hangar mark: the Gate app icon (public/favicon.svg) and the wordmark. Both follow the font size,
// so pass a text size class to change it.
export function Logo({ className = "text-[17px]" }: { className?: string }) {
  return (
    <span className={`inline-flex items-center gap-[0.45em] font-semibold tracking-[-0.02em] text-white ${className}`}>
      <img src={`${import.meta.env.BASE_URL}favicon.svg`} alt="" width={26} height={26} className="size-[1.5em]" />
      Hangar
    </span>
  );
}
