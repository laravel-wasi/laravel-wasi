// Minimal Inertia client bootstrap for the Laravel-WASI compare benchmark app.
import { initCounter } from "/pkg/counter.js";

function renderPage(el, page) {
  if (!el || !page) return;
  const props = page.props || {};
  if (page.component === "Counter") {
    const notes = Array.isArray(props.notes) ? props.notes : [];
    const list = notes.map((n) => `<li>${escapeHtml(String(n))}</li>`).join("");
    el.innerHTML = `
      <section class="card" data-counter-root>
        <h1>${escapeHtml(String(props.title || "Counter"))}</h1>
        <p class="subtitle">${escapeHtml(String(props.subtitle || ""))}</p>
        <div class="counter-bar">
          <span data-counter-value>${escapeHtml(String(props.initial_count ?? 0))}</span>
          <button type="button" data-counter-increment>Increment</button>
          <span data-testid="counter-status">Loading</span>
        </div>
        <ul class="notes">${list}</ul>
      </section>
    `;
    initCounter(el.querySelector("[data-counter-root]"));
  } else {
    el.innerHTML = `
      <section class="card">
        <h1>${escapeHtml(String(props.title || page.component || "About"))}</h1>
        <p class="subtitle">${escapeHtml(String(props.description || ""))}</p>
      </section>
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
