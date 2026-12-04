// The text pages: the docs and the privacy policy, each the repo's own Markdown file, so the site
// and the repo never disagree. Each page's HTML names its file with `data-doc` on #root.
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { Marked } from "marked";
import "@fontsource-variable/inter/opsz.css";
import "./index.css";
import "./analytics";
import guide from "../../docs/guide.md?raw";
import development from "../../docs/development.md?raw";
import sync from "../../docs/sync.md?raw";
import privacy from "../../PRIVACY.md?raw";
import { Logo } from "./components/Logo";

const base = import.meta.env.BASE_URL;
const repo = "https://github.com/lClayk/Hangar/blob/main/";

const pages = {
  guide: { title: "Guide", path: "docs/", text: guide, file: "docs/guide.md" },
  development: { title: "Development", path: "docs/development/", text: development, file: "docs/development.md" },
  sync: { title: "Hangar Sync", path: "docs/sync/", text: sync, file: "docs/sync.md" },
  privacy: { title: "Privacy", path: "privacy/", text: privacy, file: "PRIVACY.md" },
};
type Page = keyof typeof pages;

// A link between the repo's files goes to that file's page here; any other repo file to GitHub.
function href(link: string, from: string): string {
  if (/^([a-z]+:|#)/i.test(link)) return link;
  const [path, hash] = link.split("#");
  const file = new URL(path, `https://x/${from}`).pathname.slice(1);
  const page = Object.values(pages).find((p) => p.file === file);
  const target = file === "README.md" ? base : page ? base + page.path : repo + file;
  return hash ? `${target}#${hash}` : target;
}

// Headings get GitHub's anchors, so links like guide.md#without-the-app land on them.
function slug(text: string): string {
  return text
    .toLowerCase()
    .replace(/<[^>]+>|&#?\w+;/g, "")
    .replace(/[^\p{L}\p{N} -]/gu, "")
    .replace(/ /g, "-");
}

function render(page: Page): string {
  const { file, text } = pages[page];
  const marked = new Marked({
    renderer: {
      link({ href: link, text: label }) {
        return `<a href="${href(link, file)}">${label}</a>`;
      },
      heading({ tokens, depth }) {
        const inner = this.parser.parseInline(tokens);
        return `<h${depth} id="${slug(inner)}">${inner}</h${depth}>\n`;
      },
    },
  });
  // Trusted input: our own files, bundled at build time.
  return marked.parse(text, { async: false });
}

function Doc({ page }: { page: Page }) {
  return (
    <main className="mx-auto max-w-[46rem] px-4 py-12 sm:px-6 sm:py-16">
      <div className="flex flex-wrap items-center gap-x-6 gap-y-3">
        <a href={base} className="inline-block" aria-label="Hangar home">
          <Logo className="text-[15px]" />
        </a>
        <nav aria-label="Docs" className="flex flex-wrap gap-x-5 gap-y-1 text-[13.5px] text-faint">
          {(Object.keys(pages) as Page[]).map((key) => (
            <a
              key={key}
              href={base + pages[key].path}
              aria-current={key === page ? "page" : undefined}
              className={key === page ? "text-title" : "hover:text-text"}
            >
              {pages[key].title}
            </a>
          ))}
        </nav>
      </div>
      <article className="policy mt-10" dangerouslySetInnerHTML={{ __html: render(page) }} />
    </main>
  );
}

const root = document.getElementById("root")!;
createRoot(root).render(
  <StrictMode>
    <Doc page={root.dataset.doc as Page} />
  </StrictMode>,
);
