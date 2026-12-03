// Stands in for a Vite build: the page's data is in the element Inertia renders.
const page = JSON.parse(document.querySelector("[data-page]").textContent);
document.title = `${page.component} · ${document.title}`;
