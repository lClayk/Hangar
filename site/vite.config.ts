import { readFileSync } from "node:fs";
import { defineConfig, type Plugin } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import { href, pages, site } from "./src/pages";

// The landing page, the docs at /docs/ and the privacy policy at /privacy/. The site lives at
// clayk.me/hangar/ (clayk.me's Netlify build copies dist/ there), so every URL starts with /hangar/.
export default defineConfig({
  base: "/hangar/",
  plugins: [react(), tailwindcss(), markdown()],
  build: {
    rollupOptions: {
      input: {
        main: "index.html",
        guide: "docs/index.html",
        development: "docs/development/index.html",
        privacy: "privacy/index.html",
      },
    },
  },
});

// For agents: each page's Markdown at its `md` path, with absolute links, and /llms.txt listing them.
function markdown(): Plugin {
  const files = (): Record<string, string> => {
    const out: Record<string, string> = {};
    for (const page of Object.values(pages)) {
      const text = readFileSync(new URL(`../${page.file}`, import.meta.url), "utf8");
      out[page.md] = text.replace(/\]\(([^)\s]+)\)/g, (_: string, link: string) => `](${href(link, page.file, site, true)})`);
    }
    const list = Object.values(pages).map((p) => `- [${p.title}](${site}${p.md}): ${p.about}`);
    out["llms.txt"] = [
      "# Hangar",
      "",
      "> A desktop app for running a Roblox game with coding agents. Agents connect over MCP and get Studio, the game's places and Open Cloud, while Hangar shows everything they do.",
      "",
      "## Docs",
      "",
      ...list,
      "",
    ].join("\n");
    return out;
  };
  return {
    name: "hangar-markdown",
    configureServer(server) {
      server.middlewares.use((req, res, next) => {
        const path = req.url?.split("?")[0].replace(/^\/hangar\//, "");
        const text = path ? files()[path] : undefined;
        if (text === undefined) return next();
        res.setHeader("Content-Type", "text/markdown; charset=utf-8");
        res.end(text);
      });
    },
    generateBundle() {
      for (const [fileName, source] of Object.entries(files())) this.emitFile({ type: "asset", fileName, source });
    },
  };
}
