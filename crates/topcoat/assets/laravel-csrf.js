// Forward Laravel's XSRF-TOKEN cookie as X-XSRF-TOKEN on same-origin mutating fetch() calls
// (Topcoat #[procedure] POSTs and shard/page reruns) so plain HTTP LAN origins without
// Sec-Fetch-Site pass Laravel's VerifyCsrfToken middleware.
(() => {
  if (typeof globalThis === "undefined" || globalThis.__laravelTopcoatCsrfInstalled) return;
  if (typeof globalThis.fetch !== "function" || typeof document === "undefined") return;
  globalThis.__laravelTopcoatCsrfInstalled = true;
  const origFetch = globalThis.fetch.bind(globalThis);
  const readXsrfCookie = () => {
    const parts = document.cookie ? document.cookie.split("; ") : [];
    for (const part of parts) {
      if (part.startsWith("XSRF-TOKEN=")) {
        try {
          return decodeURIComponent(part.slice("XSRF-TOKEN=".length));
        } catch {
          return part.slice("XSRF-TOKEN=".length);
        }
      }
    }
    return null;
  };
  globalThis.fetch = (input, init) => {
    try {
      const req = input instanceof Request ? input : null;
      const url = new URL(req ? req.url : String(input), globalThis.location.href);
      const method = (init?.method || req?.method || "GET").toUpperCase();
      if (
        url.origin === globalThis.location.origin &&
        method !== "GET" &&
        method !== "HEAD" &&
        method !== "OPTIONS"
      ) {
        const token = readXsrfCookie();
        if (token) {
          const headers = new Headers(init?.headers || (req ? req.headers : undefined));
          if (!headers.has("X-XSRF-TOKEN") && !headers.has("X-CSRF-TOKEN")) {
            headers.set("X-XSRF-TOKEN", token);
            return origFetch(input, { ...init, headers });
          }
        }
      }
    } catch {
      // Fall through to original fetch on invalid URLs.
    }
    return origFetch(input, init);
  };
})();
