// The Hangar mark. A text wordmark until the logo is final; swap it here and every use follows.
export function Logo({ className = "" }: { className?: string }) {
  return <span className={`text-[17px] font-semibold tracking-[-0.02em] text-white ${className}`}>Hangar</span>;
}
