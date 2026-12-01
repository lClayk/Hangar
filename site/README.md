# Hangar site

The landing page. Vite, React, TypeScript and Tailwind; static output, no tracking.

```
bun install
bun run dev       # local dev server
bun run build     # type check, then build to dist/
bun run preview   # serve dist/
```

- `src/config.ts` holds the repo and release links. Both are `null` until they are public; the page shows "coming soon" states until then.
- `src/components/Logo.tsx` is the wordmark. Swap it there when the logo is final.
- `public/shots/` holds the product screenshots, each with a `-sm` crop for phones. Capture them from a demo profile (`HANGAR_DATA_DIR` on a scratch folder) with the Obsidian theme, never from a real account.
