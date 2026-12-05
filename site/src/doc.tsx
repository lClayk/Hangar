// Renders a text page (see pages.ts). Each page's HTML names its page with `data-doc` on #root.
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { Marked } from "marked";
import "@fontsource-variable/inter/opsz.css";
import "./index.css";
import "./analytics";
import guide from "../../docs/guide.md?raw";
import development from "../../docs/development.md?raw";
import privacy from "../../PRIVACY.md?raw";
import { Logo } from "./components/Logo";
import { href, pages, type Page } from "./pages";

const base = import.meta.env.BASE_URL;
const texts: Record<Page, string> = { guide, development, privacy };

// Headings get GitHub's anchors, so links like guide.md#without-the-app land on them.
function slug(html: string): string {
  return html
    .toLowerCase()
    .replace(/<[^>]+>|&#?\w+;/g, "")
    .replace(/[^\p{L}\p{N} -]/gu, "")
    .replace(/ /g, "-");
}

// The page's HTML and its sections (h2), for the sidebar.
function render(page: Page): { html: string; sections: { id: string; title: string }[] } {
  const sections: { id: string; title: string }[] = [];
  const marked = new Marked({
    renderer: {
      link({ href: link, text: label }) {
        return `<a href="${href(link, pages[page].file, base)}">${label}</a>`;
      },
      heading({ tokens, depth }) {
        const inner = this.parser.parseInline(tokens);
        const id = slug(inner);
        if (depth === 2) sections.push({ id, title: inner.replace(/<[^>]+>/g, "") });
        return `<h${depth} id="${id}">${inner}</h${depth}>\n`;
      },
    },
  });
  // Trusted input: our own files, bundled at build time.
  const html = marked.parse(texts[page], { async: false });
  return { html, sections };
}

function Doc({ page }: { page: Page }) {
  const { html, sections } = render(page);
  const keys = Object.keys(pages) as Page[];
  return (
    <div className="mx-auto max-w-[68rem] px-4 sm:px-6">
      <header className="flex h-16 items-center gap-6 border-b border-divider text-[13.5px] text-faint">
        <a href={base} aria-label="Hangar home">
          <Logo className="text-[15px]" />
        </a>
        <nav aria-label="Docs" className="flex gap-5 lg:hidden">
          {keys.map((key) => (
            <a key={key} href={base + pages[key].path} className={key === page ? "text-title" : "hover:text-text"}>
              {pages[key].title}
            </a>
          ))}
        </nav>
        <a href={base + pages[page].md} className="ml-auto hover:text-text">
          Markdown
        </a>
      </header>
      <div className="lg:grid lg:grid-cols-[13rem_minmax(0,1fr)] lg:gap-12">
        <aside className="hidden lg:block">
          <nav aria-label="Docs" className="sticky top-0 max-h-screen overflow-y-auto py-10 text-[13.5px]">
            {keys.map((key) => (
              <div key={key} className="mb-1">
                <a
                  href={base + pages[key].path}
                  aria-current={key === page ? "page" : undefined}
                  className={`block py-1 ${key === page ? "font-medium text-title" : "text-faint hover:text-text"}`}
                >
                  {pages[key].title}
                </a>
                {key === page && (
                  <div className="mb-3 mt-1 border-l border-border-2">
                    {sections.map((s) => (
                      <a key={s.id} href={`#${s.id}`} className="block py-[3px] pl-3 text-faint hover:text-text">
                        {s.title}
                      </a>
                    ))}
                  </div>
                )}
              </div>
            ))}
          </nav>
        </aside>
        <article className="policy min-w-0 max-w-[44rem] py-10 pb-24" dangerouslySetInnerHTML={{ __html: html }} />
      </div>
    </div>
  );
}

const root = document.getElementById("root")!;
createRoot(root).render(
  <StrictMode>
    <Doc page={root.dataset.doc as Page} />
  </StrictMode>,
);
