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

// The setup prompt: the button copies the text the page shows.
(() => {
  for (const button of document.querySelectorAll("[data-copy]")) {
    const text = document.getElementById(button.dataset.copy);
    const status = button.closest(".prompt").querySelector("[role=status]");
    button.addEventListener("click", async () => {
      try {
        await navigator.clipboard.writeText(text.textContent);
        status.textContent = "Copied. Paste it to your AI agent.";
      } catch {
        text.closest("details").open = true;
        getSelection().selectAllChildren(text);
        status.textContent = "Couldn’t copy. The prompt is selected below: press Ctrl+C (⌘C on a Mac).";
      }
    });
    button.hidden = false;
  }
})();

// The documentation: a button to copy each block of code.
(() => {
  if (!navigator.clipboard) return;
  for (const code of document.querySelectorAll(".docs pre > code")) {
    const button = document.createElement("button");
    button.type = "button";
    button.className = "copy";
    button.textContent = "Copy";
    button.addEventListener("click", async () => {
      try {
        await navigator.clipboard.writeText(code.textContent.trimEnd());
        button.textContent = "Copied";
      } catch {
        button.textContent = "Couldn’t copy";
      }
      setTimeout(() => (button.textContent = "Copy"), 2000);
    });
    const box = document.createElement("div");
    box.className = "code";
    code.parentElement.replaceWith(box);
    box.append(code.parentElement, button);
  }
})();

// The public page: plays the sample once it is in view, and lets people stop all movement.
(() => {
  const demo = document.getElementById("demo");
  if (!demo || matchMedia("(prefers-reduced-motion: reduce)").matches) return;
  const posts = [...demo.querySelectorAll(".feed li")], locks = [...demo.querySelectorAll("[data-from]")];
  const again = document.getElementById("again"), still = document.getElementById("still");
  let timer = 0;

  function show(step) { // how many messages have been posted
    posts.forEach((post, i) => post.classList.toggle("said", i < step));
    for (const lock of locks) {
      lock.hidden = step < +lock.dataset.from || step >= +(lock.dataset.to || Infinity);
    }
  }
  function finish() {
    clearInterval(timer);
    show(posts.length);
    demo.classList.remove("playing");
  }
  function play() {
    clearInterval(timer);
    demo.classList.add("playing");
    let step = 0;
    show(step);
    timer = setInterval(() => (step < posts.length ? show(++step) : finish()), 1700);
  }
  const start = new IntersectionObserver((seen) => {
    if (!seen.some((s) => s.isIntersecting)) return;
    start.disconnect();
    if (!document.body.classList.contains("paused")) play();
  }, { threshold: 0.25 });
  start.observe(demo);

  const away = new IntersectionObserver((seen) => {
    for (const s of seen) s.target.classList.toggle("away", !s.isIntersecting);
  });
  document.querySelectorAll(".lines").forEach((drawing) => away.observe(drawing));

  again.addEventListener("click", play);
  still.addEventListener("click", () => {
    const paused = document.body.classList.toggle("paused");
    still.textContent = paused ? "Resume motion" : "Pause motion";
    if (paused) finish();
  });
  again.hidden = still.hidden = false;
})();
