// The text pages: each one is a Markdown file from the repo, shown as a page at `path` and served as
// raw Markdown at `md` for agents. The Vite config and the page renderer both read this table.
export const pages = {
  guide: {
    title: "Guide",
    about: "Setting up Hangar, agents, places and sync, lanes, keys and rules, Studio tools, skills.",
    file: "docs/guide.md",
    path: "docs/",
    md: "docs/index.md",
  },
  development: {
    title: "Development",
    about: "Building and testing Hangar, releases, its data files and the code layout.",
    file: "docs/development.md",
    path: "docs/development/",
    md: "docs/development.md",
  },
  privacy: {
    title: "Privacy",
    about: "What the app and the website send, and your rights.",
    file: "PRIVACY.md",
    path: "privacy/",
    md: "privacy.md",
  },
} as const;
export type Page = keyof typeof pages;

// Where the site lives, for links in the Markdown copies agents fetch on their own.
export const site = "https://clayk.me/hangar/";
const repo = "https://github.com/lClayk/Hangar/blob/main/";

// Rewrites a link in repo file `from`: a link to another page's file goes to that page here (its
// Markdown copy when `md`), the README to the landing page, any other repo file to GitHub.
export function href(link: string, from: string, base: string, md = false): string {
  if (/^([a-z]+:|#)/i.test(link)) return link;
  const [path, hash] = link.split("#");
  const file = new URL(path, `https://x/${from}`).pathname.slice(1);
  const page = Object.values(pages).find((p) => p.file === file);
  const target = file === "README.md" ? base : page ? base + (md ? page.md : page.path) : repo + file;
  return hash ? `${target}#${hash}` : target;
}
