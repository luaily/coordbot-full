// Keeps an open project page current. Everything also works without this script.
(() => {
  const page = document.querySelector("[data-stamp]");
  if (!page) return;
  let seen = page.dataset.stamp, last = Date.now(), busy = false;

  // Never replace something a person is using: a half-written answer, or a focused button.
  const inUse = (part) => part.contains(document.activeElement) ||
    [...part.querySelectorAll("textarea")].some((t) => t.value !== "");

  async function look() {
    if (busy || document.hidden) return;
    busy = true;
    try {
      const res = await fetch(page.dataset.check, { redirect: "error" });
      if (!res.ok) return res.status === 401 || res.status === 404 ? location.reload() : undefined;
      const stamp = await res.text();
      if (stamp === seen && Date.now() - last < 60000) return; // times on the page still age
      const html = await (await fetch(location.href, { redirect: "error" })).text();
      const fresh = new DOMParser().parseFromString(html, "text/html");
      let skipped = false;
      for (const part of document.querySelectorAll("[data-part]")) {
        const next = fresh.getElementById(part.id);
        if (!next || next.innerHTML === part.innerHTML) continue;
        if (inUse(part)) skipped = true;
        else part.replaceChildren(...next.childNodes);
      }
      if (!skipped) [seen, last] = [stamp, Date.now()];
    } catch { /* offline: try again next time */ } finally { busy = false; }
  }
  setInterval(look, 5000);
  document.addEventListener("visibilitychange", look);
})();
