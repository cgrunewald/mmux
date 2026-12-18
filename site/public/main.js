const $ = (q) => document.querySelector(q),
  all = (q) => [...document.querySelectorAll(q)];
const skins = {
  orbit: [
    "Orbit",
    "Keep the agent queue in sight. Jump to the pane that needs you.",
    "Agent priority rail and sunset artwork beside three terminals",
  ],
  atlas: [
    "Atlas",
    "Follow the fleet from a single rail of machines, sessions and branches.",
    "Teal topology map above host availability and a session list",
  ],
  proof: [
    "Proof",
    "Read a diff beside your code in a quiet, paper-colored workspace.",
    "Ivory review workspace with editor, tests and a native diff inspector",
  ],
};
const apps = {
  pinboard: [
    "Pinboard",
    "Give your agents one infinite canvas. Leave a task on a dev box, tag a human and check it off on the Mac.",
    "Role requests · Signals · MCP",
    "canvas",
    "Pinboard open in an mmux pane beside a devbox-7 shell that just added a task for @maya",
  ],
  sonar: [
    "Sonar",
    "Time a round trip from each machine to a shared station. Select a probe to inspect its history, or sweep the whole mesh.",
    "Round trips · Broadcast signals",
    "map",
    "Sonar in an mmux pane: round trips from five machines to the station on beads-hub",
  ],
  parcel: [
    "Parcel",
    "Drop a PNG or JPEG in a remote outbox. Review it on the Mac, filter by machine and check its content ID.",
    "Fleet KV · Durable RPC · Blobs",
    "inbox",
    "Parcel in an mmux pane showing a render from devbox-7 and its content ID, beside the shell that sent it",
  ],
  projects: [
    "Projects",
    "Point a workspace at a project. Agents started there get its brief and write their updates, follow-ups and todos back into it.",
    "Agent tools · Start context · Live settings",
    "project",
    "A project page in an mmux pane beside Claude Code on devbox-7: the status, update and todo it just wrote into the project",
  ],
};
// where each app lives in the repository
const appDir = (key) => (key === "projects" ? "apps/" : "examples/apps/") + key;
const films = {
  skins: "Three ways to work",
  pinboard: "A note from a remote agent",
  sonar: "A pulse across the mesh",
  parcel: "The journey of a render",
  projects: "Agents keep the project current",
};
const lengths = { skins: "0:34", pinboard: "0:35", sonar: "0:40", parcel: "0:30", projects: "0:51" };
const viewer = $("#viewer"),
  guide = $("#guide"),
  reduce = matchMedia("(prefers-reduced-motion: reduce)");
let skin = "atlas",
  app = "pinboard";
function changeImage(img, src, description) {
  img.src = "media/" + src;
  img.alt = description;
  if (!reduce.matches)
    img.animate(
      [
        { opacity: 0.35, transform: "translateY(4px)" },
        { opacity: 1, transform: "none" },
      ],
      { duration: 320, easing: "ease-out" },
    );
}
function control(kind, fn) {
  const group = all("[data-" + kind + "]");
  group.forEach((button, index) => {
    button.onclick = () => {
      group.forEach((b) => b.setAttribute("aria-pressed", b === button));
      fn(button.dataset[kind]);
    };
    button.onkeydown = (e) => {
      if (!["ArrowLeft", "ArrowRight"].includes(e.key)) return;
      e.preventDefault();
      const next = group[(index + (e.key === "ArrowLeft" ? -1 : 1) + group.length) % group.length];
      next.focus();
      next.click();
    };
  });
}
control("skin", (name) => {
  skin = name;
  const [title, description, alt] = skins[name];
  stopInline($(".screen"));
  changeImage($("#enlarge img"), name + ".png", alt);
  $("#description").textContent = description;
  $("#skin-guide").firstChild.textContent = "Install " + title + " ";
  $("#enlarge").setAttribute("aria-label", "Enlarge " + title);
});
control("app", (name) => {
  app = name;
  const [title, body, proto, , alt] = apps[name];
  $("#appdesc").textContent = body;
  $(".protocol").textContent = proto;
  $(".app-preview").dataset.current = name;
  stopInline($(".app-preview"));
  changeImage($("#app-film img"), "app-" + name + ".jpg", alt);
  $("#app-film").dataset.film = name;
  $("#app-film").setAttribute("aria-label", "Watch " + title);
  $("#film-label").textContent = "Watch " + title;
  $("#film-label").nextElementSibling.textContent = lengths[name];
  $("#app-guide").firstChild.textContent = "Install " + title + " ";
});
function show(content) {
  viewer.querySelector(".content").replaceChildren(content);
  viewer.showModal();
}
$("#enlarge").onclick = () => show($("#enlarge img").cloneNode());
// Films play inline, in place of the still that was clicked. One plays at a time.
function film(n) {
  const video = document.createElement("video");
  video.src = "media/" + n + ".mp4";
  video.poster = "media/" + n + "-poster.jpg";
  video.className = "inline";
  video.controls = true;
  video.playsInline = true;
  video.preload = "auto";
  if (location.protocol !== "file:") {
    const track = document.createElement("track");
    track.kind = "captions";
    track.srclang = "en";
    track.label = "English";
    track.src = "media/" + n + ".vtt";
    video.append(track);
  }
  video.setAttribute("aria-label", films[n] + ", a live capture with each step labelled");
  video.onerror = () => {
    const fallback = document.createElement("a");
    fallback.className = "inline fallback";
    fallback.href = "media/" + n + ".mp4";
    fallback.textContent = "Open the MP4 directly ↗";
    video.replaceWith(fallback);
  };
  video.addEventListener("play", () => {
    for (const v of all("video.inline")) if (v !== video) v.pause();
  });
  return video;
}
// slot: the element that holds the still; trigger: the button replaced by the video
function playInline(slot, trigger, n) {
  stopInline(slot);
  const video = film(n);
  trigger.hidden = true;
  slot.classList.add("playing");
  trigger.after(video);
  video.play().catch(() => {});
  video.focus({ preventScroll: true });
  return video;
}
function stopInline(slot) {
  const v = slot.querySelector(".inline");
  if (!v) return;
  if (v.tagName === "VIDEO") {
    v.onerror = null;
    v.pause();
    v.removeAttribute("src");
    v.load();
  }
  v.remove();
  slot.classList.remove("playing");
  for (const b of slot.querySelectorAll("[hidden]")) b.hidden = false;
}
for (const [key, label] of Object.entries(films)) {
  const tile = document.createElement("div");
  tile.className = "film";
  tile.innerHTML =
    '<div class="still"><button data-film="' +
    key +
    '" aria-label="Play ' +
    label +
    ", " +
    lengths[key] +
    '"><img loading="lazy" src="media/' +
    key +
    '-poster.jpg" width="960" height="540" alt=""><i><svg aria-hidden="true"><use href="#play"/></svg></i></button></div>' +
    '<p class="filmname">' +
    label +
    "<small>" +
    lengths[key] +
    "</small></p>";
  $(".films").append(tile);
}
for (const b of all(".films [data-film]")) b.onclick = () => playInline(b.parentElement, b, b.dataset.film);
$("#app-film").onclick = () => playInline($(".app-preview"), $("#app-film"), app);
// the hero's demo plays in the skins screen just below it
$(".hero [data-film]").onclick = () => {
  const screen = $(".screen");
  screen.scrollIntoView({ behavior: reduce.matches ? "auto" : "smooth", block: "center" });
  playInline(screen, $("#enlarge"), "skins");
};
for (const d of [guide, viewer]) {
  d.querySelector(".close").onclick = () => d.close();
  d.onclick = (e) => {
    if (e.target !== d) return;
    const r = d.getBoundingClientRect();
    if (e.clientX < r.left || e.clientX > r.right || e.clientY < r.top || e.clientY > r.bottom) d.close();
  };
}
function setup(isApp) {
  const key = isApp ? app : skin;
  $("#guide-title").textContent = (isApp ? apps : skins)[key][0];
  $("#requirements").textContent =
    "In a clone of github.com/cgrunewald/mmux, run these commands on your Mac. " +
    (isApp
      ? "Configure your fleet and install Node 22.18+ on eligible machines first."
      : "Review the skin audit before accepting installation.");
  $("#guide code").textContent =
    "git clone https://github.com/cgrunewald/mmux\ncd mmux\n" +
    (isApp
    ? "mmux apps install ./" +
      appDir(key) +
      "\nmmux app 'open app:" +
      key +
      "/" +
      apps[key][3] +
      " --split right'"
    : "mmux herdr audit ./examples/skins/" +
      key +
      "\nmmux herdr add ./examples/skins/" +
      key +
      "\nmmux herdr check --strict " +
      key +
      "\nmmux herdr use " +
      key);
  $("#next").textContent = isApp
    ? "Review role placement and permissions before approving. See " +
      appDir(key) +
      "/README.md for usage."
    : "For matching native colors, merge terminal.toml from the skin directory into your theme settings. Return to the default window with mmux herdr use off.";
  guide.showModal();
  $("#guide-title").focus();
}
$("#app-guide").onclick = () => setup(true);
$("#skin-guide").onclick = () => setup(false);
for (const box of all(".code")) {
  const b = document.createElement("button");
  b.setAttribute("aria-label", "Copy command");
  b.innerHTML = '<svg aria-hidden="true"><use href="#copy"/></svg>';
  const label = b.innerHTML;
  let timer;
  b.onclick = async () => {
    const code = box.querySelector("code");
    try {
      await navigator.clipboard.writeText(code.textContent);
      b.textContent = "✓";
      b.setAttribute("aria-label", "Copied");
    } catch {
      const r = document.createRange();
      r.selectNodeContents(code);
      const sel = getSelection();
      sel.removeAllRanges();
      sel.addRange(r);
      b.textContent = "⌘C";
    }
    clearTimeout(timer);
    timer = setTimeout(() => {
      b.innerHTML = label;
      b.setAttribute("aria-label", "Copy command");
    }, 1900);
  };
  box.append(b);
}
$("#simulate").onclick = () => {
  const off = $(".network").classList.toggle("offline");
  $("#simulate").setAttribute("aria-pressed", off);
  $("#simlabel").textContent = off ? "Reconnect" : "Simulate a drop";
  $(".computer small").textContent = off ? "Offline" : "Connected";
  $("#network-note").textContent = off
    ? "Illustration · Remote work continues"
    : "Illustration · Three sessions resumed";
};
const menu = $(".menu");
function nav(open) {
  menu.setAttribute("aria-expanded", open);
  $("#navigation").classList.toggle("open", open);
}
menu.onclick = () => nav(menu.getAttribute("aria-expanded") !== "true");
document.addEventListener("click", (e) => {
  if (!menu.contains(e.target)) nav(false);
});
document.addEventListener("keydown", (e) => {
  if (e.key === "Escape" && menu.getAttribute("aria-expanded") === "true") {
    nav(false);
    menu.focus();
  }
});

// GitHub star count on the header button (public API, cached an hour; hidden if it can't load)
(async () => {
  const el = $(".repo .stars");
  if (!el) return;
  const show = (n) => {
    if (typeof n !== "number" || n < 1) return;
    el.lastElementChild.textContent = n >= 1000 ? (n / 1000).toFixed(n >= 10000 ? 0 : 1) + "k" : String(n);
    el.closest(".repo").setAttribute("aria-label", `mmux on GitHub, ${n} stars`);
    el.hidden = false;
  };
  try {
    const c = JSON.parse(localStorage.getItem("gh-stars") || "null");
    if (c && Date.now() - c.t < 36e5) return show(c.n);
  } catch {}
  try {
    const r = await fetch("https://api.github.com/repos/cgrunewald/mmux", { headers: { Accept: "application/vnd.github+json" } });
    if (!r.ok) return;
    const n = (await r.json()).stargazers_count;
    show(n);
    try {
      localStorage.setItem("gh-stars", JSON.stringify({ n, t: Date.now() }));
    } catch {}
  } catch {}
})();
