// The privacy policy page. Its text is the repo's PRIVACY.md, so the site and the repo never disagree.
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { marked } from "marked";
import "@fontsource-variable/inter/opsz.css";
import "./index.css";
import "./analytics";
import policy from "../../PRIVACY.md?raw";
import { Logo } from "./components/Logo";

// Trusted input: our own file, bundled at build time.
const html = marked.parse(policy, { async: false });

function Privacy() {
  return (
    <main className="mx-auto max-w-[46rem] px-4 py-12 sm:px-6 sm:py-16">
      <a href={import.meta.env.BASE_URL} className="inline-block" aria-label="Hangar home">
        <Logo className="text-[15px]" />
      </a>
      <article className="policy mt-10" dangerouslySetInnerHTML={{ __html: html }} />
    </main>
  );
}

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <Privacy />
  </StrictMode>,
);
