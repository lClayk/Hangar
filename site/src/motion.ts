import { useEffect, useRef, useState } from "react";

const reducedMotion = () => matchMedia("(prefers-reduced-motion: reduce)").matches;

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

// Plays a short story while its element is on screen: `step` counts up from 0, waiting `beats[i]` ms before step i + 1,
// and stops at `beats.length`. Leaving the screen entirely resets it to 0 so it plays again next time; a hidden tab
// pauses it. With reduced motion it shows `poster`, the step that tells the story on its own, and never runs.
export function useStory<T extends HTMLElement>(beats: readonly number[], poster: number, threshold = 0.35) {
  const ref = useRef<T>(null);
  const [step, setStep] = useState(0);
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    if (reducedMotion()) {
      setStep(poster);
      return;
    }
    let current = 0;
    let onScreen = false;
    let timer = 0;
    const next = () => {
      window.clearTimeout(timer);
      if (!onScreen || document.hidden || current >= beats.length) return;
      timer = window.setTimeout(() => {
        current += 1;
        setStep(current);
        next();
      }, beats[current]);
    };
    const io = new IntersectionObserver(
      ([entry]) => {
        if (entry.isIntersecting && entry.intersectionRatio >= threshold) {
          if (!onScreen) {
            onScreen = true;
            next();
          }
        } else if (!entry.isIntersecting) {
          onScreen = false;
          window.clearTimeout(timer);
          current = 0;
          setStep(0);
        }
      },
      { threshold: [0, threshold] },
    );
    io.observe(el);
    document.addEventListener("visibilitychange", next);
    return () => {
      io.disconnect();
      document.removeEventListener("visibilitychange", next);
      window.clearTimeout(timer);
    };
  }, [beats, poster, threshold]);
  return { ref, step };
}
