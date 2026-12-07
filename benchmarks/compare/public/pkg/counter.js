// Counter client module served at /pkg/counter.js for the cross-runtime comparison benchmark.
export async function getCount() {
  const res = await fetch("/api/get_count", {
    method: "POST",
    headers: { "Content-Type": "application/x-www-form-urlencoded" },
    body: "",
  });
  if (!res.ok) throw new Error(`get_count failed: ${res.status}`);
  return res.json();
}

export async function incrementCount(current, operationId) {
  const body = new URLSearchParams({
    current: String(current),
    operation_id: operationId || String(Date.now()),
  });
  const res = await fetch("/api/increment_count", {
    method: "POST",
    headers: { "Content-Type": "application/x-www-form-urlencoded" },
    body: body.toString(),
  });
  if (!res.ok) throw new Error(`increment_count failed: ${res.status}`);
  return res.json();
}

export function initCounter(root) {
  if (!root) return;
  let count = 0;
  const valueEl = root.querySelector("[data-counter-value]");
  const buttonEl = root.querySelector("[data-counter-increment]");
  const statusEl = root.querySelector("[data-testid='counter-status']");

  const render = (status) => {
    if (valueEl) valueEl.textContent = String(count);
    if (statusEl && status) statusEl.textContent = status;
  };

  getCount()
    .then((loaded) => {
      count = loaded;
      render("Ready");
    })
    .catch(() => render("Update failed"));

  if (buttonEl) {
    buttonEl.addEventListener("click", async () => {
      buttonEl.disabled = true;
      render("Saving");
      try {
        count = await incrementCount(count, crypto.randomUUID?.() || String(Date.now()));
        render("Ready");
      } catch {
        render("Update failed");
      } finally {
        buttonEl.disabled = false;
      }
    });
  }
}
