// Reports every edit (typing, deletion, paste, IME commit) of #title / #notes as a bridge request.
for (const id of ["title", "notes"]) {
  const el = document.getElementById(id);
  el.addEventListener("input", () => {
    mmux.app.request("echo", "typed", { field: id, value: el.value }).catch(() => {});
  });
}
// Enter in #title moves to #notes (a real Tab would too): proves Enter / Tab reach the page.
document.getElementById("title").addEventListener("keydown", (e) => {
  if (e.key === "Enter") { e.preventDefault(); document.getElementById("notes").focus(); }
});
window.addEventListener("load", () => document.getElementById("title").focus());
