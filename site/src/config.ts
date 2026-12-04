// Where the site links for source and downloads. Each stays null until it is
// public; every link and "coming soon" state on the page follows these two values.
export const links: { repo: string | null; release: string | null } = {
  repo: "https://github.com/lClayk/Hangar",
  release: null, // e.g. "https://github.com/<owner>/hangar/releases/latest"
};
