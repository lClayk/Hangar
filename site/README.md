# Hangar site

The landing page, at clayk.me/hangar/: clayk.me's Netlify build clones this repo, builds `site/` and serves `dist/` under `/hangar/` (Vite's `base`, so asset URLs use `import.meta.env.BASE_URL`). Vite, React, TypeScript and Tailwind; static output. Cookieless page views through PostHog when `VITE_POSTHOG_KEY` is set (`.env.production`; dev sends nothing, see `src/analytics.ts`).

```
bun install
bun run dev       # local dev server
bun run build     # type check, then build to dist/
bun run preview   # serve dist/
```

- The product tour at `/hangar/` uses `#agents`, `#places`, `#sync` and `#rules` to link directly to each example.
- `src/config.ts` holds the repo and release links.
- `src/components/Logo.tsx` pairs the Gate glyph with the wordmark. `public/favicon.svg` and `public/apple-touch-icon.png` come from `crates/app/assets/brand/generate.py`. The hero and the agent demo share the Gate illustration in `public/hangar.svg`.
- `public/shots/` holds the product screenshots, each with a `-sm` crop for phones. Capture them from a demo profile (`HANGAR_DEMO=1` and `HANGAR_DATA_DIR` on a scratch folder) with the Obsidian theme, never from a real account.
- `src/components/HeroStage.tsx` is an interactive example with fictional sessions. Approval decisions live in React state only. The other stages play short stories with `useStory` in `src/motion.ts`.

## Motion

- A story plays once each time its picture comes on screen, resets only when it is fully off screen, pauses in a hidden tab, and never loops. Nothing runs while the page sits idle.
- Animate `transform` and `opacity` only. Highlights and color changes are crossfaded layers.
- With reduced motion every story shows its poster step, the frame that tells it on its own.
