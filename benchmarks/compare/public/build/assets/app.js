// Minimal Inertia client bootstrap for the Laravel-WASI compare benchmark app.
export function bootInertia() {
  const el = document.getElementById("app");
  if (!el || !el.dataset.page) return null;
  return JSON.parse(el.dataset.page);
}
