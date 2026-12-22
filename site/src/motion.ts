import { useEffect } from "react";

// On a direct link the browser can look for the section before React has rendered it.
export function useInitialAnchor() {
  useEffect(() => {
    const hash = location.hash;
    if (!hash) return;
    void document.fonts.ready.then(() => {
      if (location.hash === hash) {
        document.getElementById(hash.slice(1))?.scrollIntoView({ behavior: "instant" });
      }
    });
  }, []);
}
