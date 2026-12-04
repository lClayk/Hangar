# Hangar site

The landing page, at clayk.me/hangar/: clayk.me's Netlify build clones this repo, builds `site/` and serves `dist/` under `/hangar/` (Vite's `base`, so asset URLs use `import.meta.env.BASE_URL`). Vite, React, TypeScript and Tailwind; static output. Cookieless page views through PostHog when `VITE_POSTHOG_KEY` is set (`.env.production`; dev sends nothing, see `src/analytics.ts`).

```
bun install
bun run dev       # local dev server
bun run build     # type check, then build to dist/
bun run preview   # serve dist/
```

- `src/config.ts` holds the repo and release links. Both are `null` until they are public; the page shows "coming soon" states until then.
- `src/components/Logo.tsx` is the mark: the Gate app icon and the wordmark. `public/favicon.svg` and `public/apple-touch-icon.png` come from `crates/app/assets/brand/generate.py`; change the icon there.
- `public/shots/` holds the product screenshots, each with a `-sm` crop for phones. Capture them from a demo profile (`HANGAR_DEMO=1` and `HANGAR_DATA_DIR` on a scratch folder) with the Obsidian theme, never from a real account.
- `src/components/*Stage.tsx` are the animated product pictures: Hangar's UI rebuilt in HTML with made-up data, each playing one short story (`useStory` in `src/motion.ts`) when it scrolls into view.

## Motion

- A story plays once each time its picture comes on screen, resets only when it is fully off screen, pauses in a hidden tab, and never loops. Nothing runs while the page sits idle.
- Animate `transform` and `opacity` only. Highlights and color changes are crossfaded layers.
- With reduced motion every story shows its poster step, the frame that tells it on its own.
