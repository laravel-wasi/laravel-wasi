// Minimal Inertia client bootstrap for the Laravel-WASI compare benchmark app.
import { initCounter } from "/pkg/counter.js";

function renderPage(el, page) {
  if (!el || !page) return;
  const props = page.props || {};
  if (page.component === "Counter") {
    const notes = Array.isArray(props.notes) ? props.notes : [];
    const list = notes.map((n) => `<li>&bull; ${escapeHtml(String(n))}</li>`).join("");
    el.innerHTML = `
      <div class="page-home">
        <section class="counter-card" data-counter-root>
          <header class="card-header">
            <div class="brand-row">
              <div class="brand-badge">L</div>
              <h1>${escapeHtml(String(props.title || "Counter"))}</h1>
            </div>
            <p class="card-subtitle">${escapeHtml(String(props.subtitle || "Server-rendered by Laravel Rust + Inertia."))}</p>
          </header>
          <div class="counter-body">
            <div class="count-box">
              <div data-counter-value>${escapeHtml(String(props.initial_count ?? 0))}</div>
              <div class="count-label">COUNT VALUE</div>
            </div>
            <button type="button" data-counter-increment>Increment Counter</button>
            <div class="status-row">
              <div class="status-dot"></div>
              <span data-testid="counter-status">Loading saved count</span>
            </div>
          </div>
          <footer class="card-footer">
            <p>The page shell stays on the server; only this counter hydrates.</p>
          </footer>
        </section>
        <aside class="aside-card">
          <p class="aside-kicker">Laravel Rust + Inertia</p>
          <h2>One server app, shared across native &amp; Wasm runtimes</h2>
          <ul class="aside-list">${list}</ul>
        </aside>
      </div>
    `;
    initCounter(el.querySelector("[data-counter-root]"));
  } else {
    el.innerHTML = `
      <div class="page-about">
        <section class="about-card">
          <h1 id="about">${escapeHtml(String(props.title || page.component || "About"))}</h1>
          <p>${escapeHtml(String(props.description || ""))}</p>
        </section>
      </div>
    `;
  }
}

function escapeHtml(value) {
  return value
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;");
}

export function bootInertia() {
  const el = document.getElementById("app");
  if (!el) return null;
  const data = document.querySelector('script[data-page="app"][type="application/json"]');
  const raw = data?.textContent || el.dataset.page;
  if (!raw) return null;
  const page = JSON.parse(raw);
  renderPage(el, page);
  return page;
}

if (typeof document !== "undefined") {
  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", () => bootInertia(), { once: true });
  } else {
    bootInertia();
  }
}
