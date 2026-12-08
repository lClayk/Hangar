// Page view statistics without an SDK: one cookieless `$pageview` per page to PostHog's EU cloud,
// with the page address, referrer and user agent. Nothing is stored in or read from browser storage;
// PostHog derives a daily visitor hash from the request and keeps no IP. Off for browsers that send
// Global Privacy Control or Do Not Track, and unless VITE_POSTHOG_KEY is set at build time (`.env.production` sets it for the
// deployed site; dev builds send nothing).
const key = import.meta.env.VITE_POSTHOG_KEY as string | undefined;

// Global Privacy Control is newer than Do Not Track and missing from the DOM typings.
const gpc = (navigator as Navigator & { globalPrivacyControl?: boolean }).globalPrivacyControl === true;

if (key && !gpc && navigator.doNotTrack !== "1") {
  const body = JSON.stringify({
    api_key: key,
    event: "$pageview",
    // PostHog's cookieless sentinel: the server swaps it for the daily hash.
    distinct_id: "$posthog_cookieless",
    properties: {
      $cookieless_mode: true,
      $process_person_profile: false,
      $current_url: location.origin + location.pathname,
      $host: location.host,
      $pathname: location.pathname,
      $referrer: document.referrer || "$direct",
      $raw_user_agent: navigator.userAgent,
    },
  });
  void fetch("https://eu.i.posthog.com/i/v0/e/", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body,
    keepalive: true,
  }).catch(() => {});
}
