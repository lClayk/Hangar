// Cookieless page analytics: PostHog (EU) counts page views and nothing else, with no cookies or
// storage and no autocapture, replay, surveys or heatmaps. Off unless VITE_POSTHOG_KEY is set at
// build time (`.env.production` sets it for the deployed site; dev builds send nothing). The
// library loads in its own chunk, only when the key is there.
const key = import.meta.env.VITE_POSTHOG_KEY as string | undefined;

if (key) {
  void import("posthog-js").then(({ default: posthog }) =>
    posthog.init(key, {
      api_host: "https://eu.i.posthog.com",
      cookieless_mode: "always",
      persistence: "memory",
      capture_pageview: true,
      capture_pageleave: false,
      autocapture: false,
      rageclick: false,
      capture_dead_clicks: false,
      capture_heatmaps: false,
      capture_exceptions: false,
      capture_performance: false,
      disable_session_recording: true,
      disable_surveys: true,
      disable_product_tours: true,
      disable_conversations: true,
      disable_web_experiments: true,
      advanced_disable_flags: true,
      disable_external_dependency_loading: true,
    }),
  );
}
