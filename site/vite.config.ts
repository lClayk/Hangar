import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

// Two pages: the landing page and the privacy policy at /privacy/. The site lives at
// clayk.me/hangar/ (clayk.me's Netlify build copies dist/ there), so every URL starts with /hangar/.
export default defineConfig({
  base: "/hangar/",
  plugins: [react(), tailwindcss()],
  build: {
    rollupOptions: {
      input: { main: "index.html", privacy: "privacy/index.html" },
    },
  },
});
