# Hangar site

The landing page, at clayk.me/hangar/: clayk.me's Netlify build clones this repo, builds `site/` and serves `dist/` under `/hangar/` (Vite's `base`, so asset URLs use `import.meta.env.BASE_URL`). Vite, React, TypeScript and Tailwind; static output. Cookieless page views through PostHog when `VITE_POSTHOG_KEY` is set (`.env.production`; dev sends nothing, see `src/analytics.ts`).

```
bun install
bun run dev       # local dev server
bun run build     # type check, then build to dist/
bun run preview   # serve dist/
```

- `src/config.ts` holds the repo and release links.
- `src/components/Logo.tsx` pairs the Gate glyph with the wordmark. `public/favicon.svg` and `public/apple-touch-icon.png` come from `crates/app/assets/brand/generate.py`.
- `src/home/` is the page. `Home.tsx` holds its order and copy. `#agents`, `#sync`, `#playtests`, `#live`, `#app`, `#tools`, `#rules` and `#download` link to its sections.
- The hangar at the top is a line drawing (`Hero.tsx`, `line.tsx`). Scrolling flies into it: `Hall.tsx` keeps the stage in place, `flight.ts` moves the camera through the three.js hall (`world.ts`) and the four boards (`Stations.tsx`), and `route.ts` says where each board starts and ends. Small windows, reduced motion and browsers without WebGL get the same boards as plain sections, without three.js.
- Demo sessions, files and approvals are made up and live in React state only.

## Studio pictures

`src/home/shots/` holds photographs of real Studio windows, packed as whole pictures plus sheets of the parts that change. `scenes/studio/` makes them, on Windows:

1. `python build.py <folder>` writes the demo places and `Build.luau` as `.rbxmx` files. Insert them into ServerStorage of an empty baseplate.
2. Run `require(game.ServerStorage.Build:Clone()).shoot(what, from)` while `python shoot.py <process id> <title> <folder> <seconds> [width height]` photographs that window. Use one folder per shoot: `stills` from 0, `shop` from 2 and `door` from 20 at 1200 x 812, then `obby` from 40, `fail` from 60 and `win` from 100 at 1400 x 688. `play/060.png` is the first picture of `fail` taken in a playtest's client, for Studio's play controls.
3. `python frame.py <photos> <Studio's content/fonts> <shots>` cuts the window narrower, takes out the file path, account picture and update button, and packs the result.

Trees come from Roblox's Synty Nature Pack (`ServerStorage.Synty`). Check every picture for names, IDs and paths before committing it.

## Motion

- Nothing runs while the page sits idle. The hall draws only while scrolling or settling.
- With reduced motion there is no flight, and tasks show their result at once.
