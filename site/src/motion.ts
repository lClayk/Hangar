import { useEffect, useRef, useState } from "react";

const reducedMotion = () => matchMedia("(prefers-reduced-motion: reduce)").matches;

// Marks an element with `data-in` the first time a good part of it is on screen, so CSS can light it up once.
export function useInView<T extends HTMLElement>(threshold = 0.25) {
  const ref = useRef<T>(null);
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const io = new IntersectionObserver(
      ([entry]) => {
        if (!entry.isIntersecting) return;
        el.dataset.in = "";
        io.disconnect();
      },
      { threshold },
    );
    io.observe(el);
    return () => io.disconnect();
  }, [threshold]);
  return ref;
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
