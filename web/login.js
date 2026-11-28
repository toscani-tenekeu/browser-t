const f = document.getElementById("f");
const err = document.getElementById("err");
const go = document.getElementById("go");
f.addEventListener("submit", async (e) => {
  e.preventDefault();
  err.textContent = "";
  go.disabled = true;
  try {
    const r = await fetch("/api/login", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ password: document.getElementById("pw").value }),
    });
    if (r.ok) { location.href = "/"; return; }
    const j = await r.json().catch(() => ({}));
    err.textContent = j.error || "Sign in failed.";
  } catch {
    err.textContent = "The server could not be reached.";
  }
  go.disabled = false;
});
