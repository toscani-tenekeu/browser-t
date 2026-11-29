const f = document.getElementById("f");
const pw = document.getElementById("pw");
const err = document.getElementById("err");
const go = document.getElementById("go");
const eye = document.getElementById("eye");

const sync = () => { go.disabled = pw.value.length === 0; };
pw.addEventListener("input", () => { sync(); err.textContent = ""; pw.removeAttribute("aria-invalid"); });
sync();

eye.addEventListener("click", () => {
  const show = pw.type === "password";
  pw.type = show ? "text" : "password";
  eye.setAttribute("aria-pressed", String(show));
  eye.setAttribute("aria-label", show ? "Hide password" : "Show password");
  pw.focus();
});

document.getElementById("theme").addEventListener("click", () => {
  const next = document.documentElement.getAttribute("data-theme") === "dark" ? "light" : "dark";
  document.documentElement.setAttribute("data-theme", next);
  try { localStorage.setItem("bt-theme", next); } catch {}
});

f.addEventListener("submit", async (e) => {
  e.preventDefault();
  if (!pw.value) return;
  err.textContent = "";
  go.disabled = true;
  go.classList.add("busy");
  go.querySelector("span").textContent = "Signing in";
  try {
    const r = await fetch("/api/login", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ password: pw.value }),
    });
    if (r.ok) { location.href = "/"; return; }
    const j = await r.json().catch(() => ({}));
    err.textContent = j.error || "Sign in failed.";
    pw.setAttribute("aria-invalid", "true");
    pw.select();
  } catch {
    err.textContent = "The server could not be reached.";
  }
  go.classList.remove("busy");
  go.querySelector("span").textContent = "Sign in";
  sync();
});

// Version in the footer, linking to its release notes.
fetch("/api/version").then((r) => r.json()).then((v) => {
  const a = document.getElementById("ver");
  a.textContent = "v" + v.version;
  a.href = `${v.repo}/releases/tag/v${v.version}`;
}).catch(() => {});
