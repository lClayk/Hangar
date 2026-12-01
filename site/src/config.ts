// Where the site links for source and downloads. Both stay null until the repo and the first
// release are public; every link and "coming soon" state on the page follows these two values.
export const links: { repo: string | null; release: string | null } = {
  repo: null, // e.g. "https://github.com/<owner>/hangar"
  release: null, // e.g. "https://github.com/<owner>/hangar/releases/latest"
};
