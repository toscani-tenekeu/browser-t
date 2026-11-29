// Applies the saved theme before first paint (light, dark, or the system setting).
(function () {
  var t = null;
  try { t = localStorage.getItem("bt-theme"); } catch (e) {}
  if (!t) t = window.matchMedia && matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";
  document.documentElement.setAttribute("data-theme", t);
})();
