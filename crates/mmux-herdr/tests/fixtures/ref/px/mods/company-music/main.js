import { View, div, svg } from "gpui-kit";
import { v_flex, h_flex, InputState, Input } from "gpui-base";
import { theme, run, shared, setShared, closeOverlay, checking, appHome, exec, window, props, readTextFile, writeTextFile, settings } from "herdr";

const MONO = "JetBrains Mono, Menlo, monospace";
const VOLUME_KEY = "pixel-hq.music.volume";
const VOLUME_STEP = 10;
const SETUP_KEY = "pixel-hq.music-setup";
const SEARCH_SOURCE_KEY = "pixel-hq.music-search.source";
const SEARCH_STATE_KEY = "pixel-hq.music-search";
const SEARCH_LIMIT = 8;
const INSTALL_TIMEOUT = 600000;
const INSTALL_EXIT_MARKER = "PIXEL_HQ_INSTALL_EXIT=";
const INSTALLER_NAMES = { macos: "Homebrew", linux: "pip / system packages", windows: "pip / WinGet" };
const LINUX_INSTALL = `
export PIP_NO_INPUT=1 PYTHONUNBUFFERED=1
install_system() {
  package=$1
  if command -v apt-get >/dev/null && {
    printf 'Installing %s with APT\\n' "$package"
    { [ "$package" != ffmpeg ] || sudo -n apt-get update; } &&
      sudo -n apt-get install -y "$package"
  }; then
    return 0
  fi
  if command -v dnf >/dev/null && {
    printf 'Installing %s with DNF\\n' "$package"
    sudo -n dnf install -y "$package"
  }; then
    return 0
  fi
  if command -v pacman >/dev/null; then
    printf 'Installing %s with Pacman\\n' "$package"
    sudo -n pacman -S --noconfirm "$package"
    return $?
  fi
  return 1
}
install_ytdlp() {
  for python in python3 python; do
    command -v "$python" >/dev/null || continue
    printf 'Installing yt-dlp with %s -m pip\\n' "$python"
    "$python" -m pip install --upgrade yt-dlp && return 0
  done
  for pip in pip3 pip; do
    command -v "$pip" >/dev/null || continue
    printf 'Installing yt-dlp with %s\\n' "$pip"
    "$pip" install --upgrade yt-dlp && return 0
  done
  install_system yt-dlp
}
status=0
for target do
  case "$target" in
    ffmpeg) install_system ffmpeg || status=$? ;;
    yt-dlp) install_ytdlp || status=$? ;;
  esac
done
exit "$status"`;

function powerShellArgs(script) {
  return ["-NoProfile", "-NonInteractive", "-Command", script];
}

function powerShellString(value) {
  return `'${value.replace(/'/g, "''")}'`;
}

function windowsInstallScript(logPath, packages) {
  const targets = packages.map(powerShellString).join(", ");
  return `
$log = [System.IO.StreamWriter]::new(${powerShellString(logPath)}, $false, [System.Text.UTF8Encoding]::new($false))
$log.AutoFlush = $true
$env:PIP_NO_INPUT = '1'
$env:PYTHONUNBUFFERED = '1'
$wingetArgs = @('install', '--exact', '--accept-package-agreements', '--accept-source-agreements', '--disable-interactivity', '--id')
function Invoke-Installer($command, [string[]]$arguments) {
  if (-not (Get-Command $command -CommandType Application -ErrorAction SilentlyContinue)) {
    $log.WriteLine('Command unavailable: ' + $command)
    return 1
  }
  $log.WriteLine('Running ' + $command + ' ' + ($arguments -join ' '))
  & $command @arguments 2>&1 | ForEach-Object {
    $line = if ($_ -is [System.Management.Automation.ErrorRecord]) { $_.Exception.Message } else { [string]$_ }
    if ($line) { $log.WriteLine($line) }
  }
  return $LASTEXITCODE
}
function Install-YtDlp {
  foreach ($python in @('python', 'py', 'python3')) {
    if ((Invoke-Installer $python @('-m', 'pip', 'install', '--upgrade', 'yt-dlp')) -eq 0) { return 0 }
  }
  foreach ($pip in @('pip', 'pip3')) {
    if ((Invoke-Installer $pip @('install', '--upgrade', 'yt-dlp')) -eq 0) { return 0 }
  }
  return (Invoke-Installer 'winget' ($wingetArgs + 'yt-dlp.yt-dlp'))
}
$status = 0
try {
  foreach ($target in @(${targets})) {
    if ($target -eq 'ffmpeg') {
      $code = Invoke-Installer 'winget' ($wingetArgs + 'Gyan.FFmpeg')
    } else {
      $code = Install-YtDlp
    }
    if ($code -ne 0) { $status = $code }
  }
} catch {
  $log.WriteLine([string]$_)
  $status = 1
} finally {
  $log.WriteLine('${INSTALL_EXIT_MARKER}' + $status)
  $log.Dispose()
}
exit $status`;
}

const notch = (c, [l, r, t, b]) => [
  div().absolute().left(l + 2).right(r + 2).top(t).bottom(b).bg(c),
  div().absolute().left(l).right(r).top(t + 2).bottom(b + 2).bg(c),
];
const box = (frame, fill, shadow) => [
  ...notch(shadow, [2, 0, 2, 0]),
  ...notch(frame, [0, 2, 0, 2]),
  ...notch(fill, [2, 4, 2, 4]),
];

async function ensureMusicHotkey(cx) {
  try {
    if (cx && typeof cx.bind_keys === "function") {
      cx.bind_keys([{ keystroke: "ctrl-shift-m", action: "mod.open:company-music" }]);
    }
  } catch {}
  try {
    const home = appHome();
    if (!home) return;
    const path = `${home}/keys.json`;
    const raw = await readTextFile(path).catch(() => null);
    if (!raw) return;
    const parsed = JSON.parse(raw);
    let changed = false;
    if (parsed.global && parsed.global["ctrl-shift-m"] !== "mod.open:company-music") {
      parsed.global["ctrl-shift-m"] = "mod.open:company-music";
      changed = true;
    }
    if (parsed.terminal && parsed.terminal["ctrl-shift-m"] !== "mod.open:company-music") {
      parsed.terminal["ctrl-shift-m"] = "mod.open:company-music";
      changed = true;
    }
    if (changed) {
      await writeTextFile(path, JSON.stringify(parsed, null, 2), raw);
    }
  } catch {}
}

async function syncSettingsVisibility(disabled) {
  try {
    const home = appHome();
    if (!home) return;
    const path = `${home}/settings.json`;
    const raw = await readTextFile(path).catch(() => null);
    if (!raw) return;
    const parsed = JSON.parse(raw);
    let changed = false;
    if (disabled) {
      if (parsed.musicbox !== false) {
        parsed.musicbox = false;
        changed = true;
      }
    } else {
      if ("musicbox" in parsed) {
        delete parsed.musicbox;
        changed = true;
      }
    }
    if (changed) {
      await writeTextFile(path, JSON.stringify(parsed, null, 2), raw);
    }
  } catch {}
}

let detectedPythonBin = null;

async function getPythonBin() {
  if (detectedPythonBin) return detectedPythonBin;
  const script = `${appHome()}/mods/company-music/player.py`;
  const isWin = window()?.platform === "windows" || appHome().includes(":") || appHome().includes("\\");
  const isMac = window()?.platform === "macos";
  const candidates = isWin ? ["python", "py", "python3"] : ["python3", "python"];
  if (isMac) candidates.unshift("/opt/homebrew/bin/python3", "/usr/local/bin/python3");
  for (const bin of candidates) {
    const r = await exec(bin, [script, "check"], { timeout: 4000 }).catch(() => null);
    if (r?.stdout && r.stdout.includes('"status"')) {
      detectedPythonBin = bin;
      return bin;
    }
  }
  return null;
}

async function runPlayer(args, timeout = 15000) {
  const bin = await getPythonBin();
  if (!bin) return null;
  const script = `${appHome()}/mods/company-music/player.py`;
  const r = await exec(bin, [script, ...args], { timeout }).catch(() => null);
  if (!r?.stdout) return null;
  try {
    return JSON.parse(r.stdout.trim().split("\n").pop());
  } catch {
    return null;
  }
}

async function findHomebrew() {
  for (const bin of ["/opt/homebrew/bin/brew", "/usr/local/bin/brew", "brew"]) {
    const result = await exec(bin, ["--version"], { timeout: 4000 }).catch(() => null);
    if (result?.code === 0) return bin;
  }
  return null;
}

function formatTime(seconds) {
  if (!seconds || isNaN(seconds) || seconds < 0) return "00:00";
  const s = Math.floor(seconds);
  const m = Math.floor(s / 60);
  const rem = s % 60;
  if (m >= 60) {
    const h = Math.floor(m / 60);
    const remM = m % 60;
    return `${h}:${remM.toString().padStart(2, "0")}:${rem.toString().padStart(2, "0")}`;
  }
  return `${m.toString().padStart(2, "0")}:${rem.toString().padStart(2, "0")}`;
}

function isMusicBoxHidden() {
  const sh = shared("pixel-hq.musicbox.hidden");
  if (sh !== undefined && sh !== null) return Boolean(sh);
  try {
    if (localStorage.getItem("pixel-hq.musicbox.hidden") === "true") return true;
  } catch {}
  try {
    const cfg = settings();
    if (cfg?.musicbox === false || cfg?.music?.enabled === false || cfg?.["company-music"]?.enabled === false) return true;
  } catch {}
  return false;
}

function normalizePlayableUrl(raw) {
  const text = (raw || "").trim();
  if (!text) return null;
  if (/^https?:\/\//i.test(text)) return text;
  if (!/\s/.test(text) && /^(?:www\.)?(?:youtube\.com\/|youtu\.be\/|music\.youtube\.com\/|soundcloud\.com\/)/i.test(text)) {
    return `https://${text}`;
  }
  return null;
}

const PRESETS = [
  { id: "somafm-chill", title: "SomaFM Groove Salad", desc: "Ambient & Downtempo", url: "https://ice2.somafm.com/groovesalad-128-mp3", tag: "Direct MP3" },
  { id: "nightwave", title: "Nightwave Plaza", desc: "Vaporwave & City Pop", url: "https://radio.plaza.one/mp3", tag: "Direct MP3" },
  { id: "defcon", title: "SomaFM DEF CON", desc: "Hacker Chiptune & Beats", url: "https://ice1.somafm.com/defcon-128-mp3", tag: "Direct MP3" },
  { id: "dronezone", title: "SomaFM Drone Zone", desc: "Ambient Space & Focus", url: "https://ice6.somafm.com/dronezone-128-mp3", tag: "Direct MP3" },
];

export default class CompanyMusic extends View {
  init(_props, cx) {
    this.error = null;
    this.searchError = null;
    this.searching = false;
    this.searchReqId = 0;
    this.selectedSearchIdx = -1;
    const savedSource = shared(SEARCH_SOURCE_KEY);
    const savedSearch = shared(SEARCH_STATE_KEY);
    const hasSavedSearch = Boolean(savedSearch && Array.isArray(savedSearch.results));
    this.searchResults = hasSavedSearch ? savedSearch.results : null;
    this.searchSource = (hasSavedSearch ? savedSearch.source : savedSource) === "soundcloud" ? "soundcloud" : "youtube";
    const initialQuery = hasSavedSearch ? String(savedSearch.query || "") : "";
    this.volumeError = null;
    this.volumeTarget = null;
    this.volumeBusy = false;
    this.busy = false;
    this.depStatus = null;
    cx.spawn(async (cx) => {
      await ensureMusicHotkey(cx);
    });
    this.showGuide = false;
    this.guideTab = window()?.platform === "windows" ? "windows" : window()?.platform === "macos" ? "macos" : "linux";
    this.installMsg = null;
    this.installSuccess = null;
    this.installProgress = null;
    this.readingInstallProgress = false;
    this.history = shared("pixel-hq.music")?.history || [];
    const curMusic = shared("pixel-hq.music");
    if (curMusic?.error && curMusic.status !== "error") {
      setShared("pixel-hq.music", { ...curMusic, error: null });
    }

    this.urlInput = InputState.new({ placeholder: "Search songs or paste a link...", value: initialQuery });
    this.urlInput.on("change", (_e, cx) => {
      this.selectedSearchIdx = -1;
      cx.notify();
    });
    this.urlInput.on("submit", (_e, cx) => {
      const selected = this.selectedSearchIdx >= 0 ? this.searchResults?.[this.selectedSearchIdx] : null;
      if (selected) {
        this.play(selected.url, selected.title, cx);
        return;
      }
      this.submitInput(cx);
    });

    this.handle = cx.focus_handle();
    this.handle.focus();
    this.urlInput.focus();

    if (checking()) return;

    cx.timer.after(150, () => this.urlInput.focus());
    this.checkDeps(cx);
    this.loadHistory(cx);
    this.syncStatus(cx);
    this.pollSetup(cx);

    cx.timer.every(1000, (cx) => {
      if (this.installing) this.pollSetup(cx);
      const music = shared("pixel-hq.music");
      if (music?.playing) cx.notify();
    });

    cx.timer.every(2000, (cx) => {
      const music = shared("pixel-hq.music");
      if (music?.status !== "buffering" && !music?.playing) return;
      this.syncStatus(cx);
    });
  }

  get installing() {
    return Boolean(shared(SETUP_KEY)?.installing);
  }

  renderInstallProgress(setup) {
    const text = this.installProgress?.logPath === setup?.logPath && this.installProgress?.text;
    return div()
      .w_full()
      .truncate()
      .text_size(10)
      .text_color("#a6adc8")
      .tooltip(text || "Waiting for installer output…")
      .child(text || "Waiting for installer output…");
  }

  pollSetup(cx) {
    const setup = shared(SETUP_KEY);
    if (!setup?.installing || this.readingInstallProgress) return;
    const expiresAt = setup.expiresAt ?? setup.startedAt + 180000;
    if (!setup.startedAt || Date.now() >= expiresAt) {
      setShared(SETUP_KEY, null);
      if (setup.logPath) this.removeInstallLog(setup);
      this.installMsg = "Installation timed out. Click Re-check or use Open Terminal.";
      if (setup.ytDlpOnly) this.error = "yt-dlp installation timed out. Try again or use Open Terminal.";
      cx.notify();
      return;
    }
    if (!setup.logPath || setup.verifying) return;

    this.readingInstallProgress = true;
    cx.spawn(async (cx) => {
      try {
        const result = await (setup.platform === "windows"
          ? exec("powershell", powerShellArgs(`[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false); Get-Content -Tail 25 -Encoding UTF8 -LiteralPath ${powerShellString(setup.logPath)}`), { timeout: 3000 })
          : exec("/usr/bin/tail", ["-c", "4096", setup.logPath], { timeout: 2000 })).catch(() => null);
        const current = shared(SETUP_KEY);
        if (current?.logPath !== setup.logPath || current.verifying || result?.code !== 0) return;
        const lines = result.stdout.replace(/\x1b\[[0-?]*[ -/]*[@-~]/g, "")
          .split(/[\r\n]+/).map((line) => line.trim()).filter((line) => /[\p{L}\p{N}]/u.test(line));
        const lastLine = lines.pop();
        const exitCode = lastLine?.startsWith(INSTALL_EXIT_MARKER) ? Number(lastLine.slice(INSTALL_EXIT_MARKER.length)) : null;
        const detail = exitCode === null ? lastLine : lines.pop();
        if (detail && (this.installProgress?.logPath !== setup.logPath || this.installProgress.text !== detail)) {
          this.installProgress = { logPath: setup.logPath, text: detail };
          cx.notify();
        }
        if (exitCode !== null) await this.finishInstall(setup, exitCode, cx);
      } finally {
        this.readingInstallProgress = false;
      }
    });
  }

  removeInstallLog(setup) {
    const result = setup.platform === "windows"
      ? exec("powershell", powerShellArgs(`Remove-Item -Force -ErrorAction SilentlyContinue -LiteralPath ${powerShellString(setup.logPath)}`), { timeout: 3000 })
      : exec("/bin/rm", ["-f", setup.logPath], { timeout: 2000 });
    result.catch(() => null);
  }

  async installDependencies(platform, packages, ytDlpOnly, cx) {
    const startedAt = Date.now();
    const setup = {
      installing: true,
      platform,
      msg: `Installing ${packages.join(", ")} via ${INSTALLER_NAMES[platform]}...`,
      startedAt,
      expiresAt: startedAt + INSTALL_TIMEOUT + 15000,
      logPath: `${appHome()}/.music-install-${startedAt}.log`,
      ytDlpOnly
    };
    this.installMsg = null;
    this.installSuccess = null;
    this.installProgress = null;
    setShared(SETUP_KEY, setup);
    cx.notify();

    let command = ["/bin/sh", "-c", LINUX_INSTALL, "pixel-hq-linux-install", ...packages];
    if (platform === "macos") {
      const brew = await findHomebrew();
      if (shared(SETUP_KEY)?.logPath !== setup.logPath) return;
      if (!brew) {
        await this.finishInstall(setup, null, cx);
        return;
      }
      command = [brew, "install", ...packages];
    }

    const script = `umask 077
log=$1
shift
{
  printf 'Starting installer…\\n'
  NONINTERACTIVE=1 HOMEBREW_NO_COLOR=1 HOMEBREW_NO_EMOJI=1 "$@"
  result=$?
  printf '\\n${INSTALL_EXIT_MARKER}%s\\n' "$result"
  exit "$result"
} > "$log" 2>&1`;
    const result = await (platform === "windows"
      ? exec("powershell", powerShellArgs(windowsInstallScript(setup.logPath, packages)), { timeout: INSTALL_TIMEOUT })
      : exec("/bin/sh", ["-c", script, "pixel-hq-install", setup.logPath, ...command], { timeout: INSTALL_TIMEOUT })).catch(() => null);
    await this.finishInstall(setup, result?.code ?? -1, cx);
  }

  async finishInstall(setup, exitCode, cx) {
    const current = shared(SETUP_KEY);
    if (current?.logPath !== setup.logPath || current.verifying) return;
    setShared(SETUP_KEY, {
      ...setup,
      verifying: true,
      expiresAt: Date.now() + 25000,
      msg: setup.ytDlpOnly ? "Verifying yt-dlp installation..." : "Verifying audio dependencies..."
    });
    try {
      const deps = await this.checkDeps(cx);
      if (shared(SETUP_KEY)?.logPath !== setup.logPath) return;
      if (setup.ytDlpOnly && deps?.has_ytdlp) {
        this.finishYtDlpInstall(cx);
      } else if (!deps?.has_player || !deps?.has_ytdlp) {
        const message = exitCode === null
          ? "Homebrew was not found. Install Homebrew, then click Re-check."
          : exitCode === 0
            ? "Some dependencies are missing. See the Terminal commands below."
            : "Automatic installation failed. Use the setup guide to install manually.";
        this.installMsg = message;
        if (setup.ytDlpOnly) this.error = `Could not install yt-dlp. ${message}`;
      }
    } finally {
      if (shared(SETUP_KEY)?.logPath === setup.logPath) {
        setShared(SETUP_KEY, null);
        this.removeInstallLog(setup);
      }
    }
  }

  async syncStatus(cx) {
    if (this.volumeBusy) return;
    const res = await runPlayer(["status"], 15000);
    if (!res || this.volumeBusy) return;
    if (Array.isArray(res.history)) {
      this.history = res.history;
    }
    if (res.status === "playing" || res.status === "error" || res.status === "idle") {
      this.busy = false;
    }
    setShared("pixel-hq.music", res);
    if (cx) cx.notify();
  }

  async checkDeps(cx) {
    detectedPythonBin = null;
    const res = await runPlayer(["check"], 4000);
    if (!res) {
      if (window()?.platform === "macos") {
        this.depStatus = { platform: "darwin", has_player: false, has_ytdlp: false };
        this.showGuide = true;
        if (cx) cx.notify();
      }
      return;
    }
    this.depStatus = { ...res, has_python: true };
    this.showGuide = !res.has_player;
    const setup = shared(SETUP_KEY);
    if (setup?.installing && !setup.expiresAt && res.has_player && res.has_ytdlp) {
      setShared(SETUP_KEY, null);
    }
    if (cx) cx.notify();
    return this.depStatus;
  }

  async loadHistory(cx) {
    const res = await runPlayer(["history"], 4000);
    if (Array.isArray(res?.history)) {
      this.history = res.history;
      if (cx) cx.notify();
    }
  }

  async clearHistory(cx) {
    this.history = [];
    const cur = shared("pixel-hq.music") || {};
    setShared("pixel-hq.music", { ...cur, history: [] });
    if (cx) cx.notify();
    await runPlayer(["clear-history"], 4000);
  }

  async openTerminal(targetOs, cx) {
    const detectedPlatform = this.platform();
    if (targetOs !== detectedPlatform) {
      this.installMsg = `Cannot open ${targetOs} terminal on ${detectedPlatform}. Switch to ${detectedPlatform} tab.`;
      if (cx) cx.notify();
      return;
    }

    this.installMsg = "Opened terminal window. Run the command and click Re-check!";
    if (cx) cx.notify();

    if (targetOs === "windows") {
      await exec("powershell", ["-NoProfile", "-Command", "Start-Process powershell -ArgumentList '-NoExit', '-Command', 'winget install Gyan.FFmpeg yt-dlp.yt-dlp'"]).catch(() => {
        exec("cmd.exe", ["/c", "start", "powershell", "-NoExit", "-Command", "winget install Gyan.FFmpeg yt-dlp.yt-dlp"]).catch(() => null);
      });
    } else if (targetOs === "macos") {
      const brew = await findHomebrew();
      const result = brew && await exec("osascript", ["-e", `tell application "Terminal" to do script "${brew} install python ffmpeg yt-dlp"`]).catch(() => null);
      if (result?.code !== 0) {
        this.installMsg = "Could not open Terminal for setup. Run the commands below in Terminal.";
        if (cx) cx.notify();
      }
    } else if (targetOs === "linux") {
      await exec("sh", ["-c", 'x-terminal-emulator -e "sudo apt-get install -y ffmpeg yt-dlp" || gnome-terminal -- bash -c "sudo apt-get install -y ffmpeg yt-dlp; exec bash" || xterm -e "sudo apt-get install -y ffmpeg yt-dlp"']).catch(() => null);
    }
  }

  async installYtDlpOnly(cx) {
    if (!this.installing) await this.installDependencies(this.platform(), ["yt-dlp"], true, cx);
  }

  finishYtDlpInstall(cx) {
    const val = this.urlInput?.value?.()?.trim();
    const playableUrl = normalizePlayableUrl(val);
    const music = shared("pixel-hq.music");
    const failedTrackUrl = music?.status === "error" && music?.error?.includes("yt-dlp")
      ? normalizePlayableUrl(music?.url)
      : null;
    const retryPlayUrl = playableUrl || failedTrackUrl;
    this.error = null;
    this.searchError = null;
    if (retryPlayUrl) {
      const startPlayback = !(music?.url === retryPlayUrl && (music.playing || music.status === "buffering"));
      this.installSuccess = startPlayback
        ? "yt-dlp installed successfully! Starting playback..."
        : "yt-dlp installed successfully!";
      if (startPlayback) cx.timer.after(600, (cx) => this.play(retryPlayUrl, null, cx));
    } else if (val) {
      this.installSuccess = "yt-dlp installed successfully! Searching...";
      cx.timer.after(600, (cx) => this.search(val, cx));
    } else {
      this.installSuccess = "yt-dlp installed successfully!";
    }
    cx.timer.after(4000, (cx) => {
      this.installSuccess = null;
      cx.notify();
    });
  }

  submitInput(cx) {
    const raw = this.urlInput?.value?.()?.trim();
    if (!raw) return;
    const playableUrl = normalizePlayableUrl(raw);
    if (playableUrl) {
      this.play(playableUrl, null, cx);
    } else if (!this.searching) {
      this.search(raw, cx);
    }
  }

  setSearchSource(source, cx) {
    const nextSource = source === "soundcloud" ? "soundcloud" : "youtube";
    if (typeof this.urlInput?.focus === "function") this.urlInput.focus();
    if (this.searchSource === nextSource) return;
    this.searchSource = nextSource;
    setShared(SEARCH_SOURCE_KEY, nextSource);
    this.selectedSearchIdx = -1;
    const raw = this.urlInput?.value?.()?.trim();
    if (raw && !normalizePlayableUrl(raw) && (this.searchResults !== null || this.searchError || this.searching)) {
      this.search(raw, cx);
      return;
    }
    if (cx) cx.notify();
  }

  clearSearch(cx) {
    this.searchReqId += 1;
    this.searching = false;
    this.searchError = null;
    this.searchResults = null;
    this.selectedSearchIdx = -1;
    setShared(SEARCH_STATE_KEY, null);
    if (typeof this.urlInput?.set_value === "function") this.urlInput.set_value("");
    if (typeof this.urlInput?.focus === "function") this.urlInput.focus();
    if (cx) cx.notify();
  }

  async search(query, cx) {
    const cleanQuery = (query || "").trim();
    if (!cleanQuery) return;
    const reqId = ++this.searchReqId;
    this.searching = true;
    this.error = null;
    this.searchError = null;
    this.selectedSearchIdx = -1;
    if (cx) cx.notify();

    try {
      const res = await runPlayer(["search", cleanQuery, this.searchSource, String(SEARCH_LIMIT)], 20000);
      if (reqId !== this.searchReqId) return;
      if (!res) {
        this.searchError = "Could not search right now. Please try again.";
      } else if (res.status === "error") {
        this.searchError = res.error || "Could not search right now. Please try again.";
      } else {
        this.searchError = null;
        this.searchResults = Array.isArray(res.results) ? res.results : [];
        setShared(SEARCH_STATE_KEY, {
          query: cleanQuery,
          source: this.searchSource,
          results: this.searchResults,
        });
      }
    } finally {
      if (reqId === this.searchReqId) {
        this.searching = false;
        if (cx) cx.notify();
      }
    }
  }

  platform() {
    return window()?.platform || (this.depStatus?.platform === "win32" ? "windows" : this.depStatus?.platform === "darwin" ? "macos" : "linux");
  }

  async runAutoInstall(targetOs, cx) {
    if (this.installing) return;
    const detectedPlatform = this.platform();
    if (targetOs !== detectedPlatform) {
      this.installMsg = `Cannot run ${targetOs} package manager on ${detectedPlatform}. Switch to ${detectedPlatform} tab.`;
      cx.notify();
      return;
    }

    const packages = [];
    if (targetOs === "macos" && !this.depStatus?.has_python) packages.push("python");
    if (!this.depStatus?.has_player) packages.push("ffmpeg");
    if (!this.depStatus?.has_ytdlp) packages.push("yt-dlp");
    if (packages.length) await this.installDependencies(targetOs, packages, false, cx);
  }

  async play(url, presetTitle, cx) {
    if (!url || !url.trim() || this.busy) return;
    const cleanUrl = url.trim();
    this.busy = true;
    this.error = null;
    this.searchError = null;

    const curMusic = shared("pixel-hq.music") || {};
    const safeTitle = presetTitle ? presetTitle.replace(/["\r\n\\|]/g, " ").trim() : null;
    const isExt = cleanUrl.includes("youtu") || cleanUrl.includes("soundcloud") || cleanUrl.includes("list=");
    const finalTitle = isExt ? null : safeTitle;

    setShared("pixel-hq.music", {
      ...curMusic,
      playing: false,
      status: "buffering",
      title: safeTitle || "Buffering stream...",
      url: cleanUrl,
      error: null,
      history: this.history && this.history.length > 0 ? this.history : (curMusic.history || [])
    });
    cx.notify();

    const args = finalTitle ? ["play", cleanUrl, finalTitle] : ["play", cleanUrl];

    let res = null;
    try {
      res = await runPlayer(args, 35000);

      if (res?.status === "error") {
        this.error = res.error;
        setShared("pixel-hq.music", {
          ...curMusic,
          playing: false,
          status: "error",
          title: "",
          url: cleanUrl,
          error: res.error,
          source: "direct",
          history: this.history && this.history.length > 0 ? this.history : (curMusic.history || [])
        });
        if (res.error.includes("Neither ffplay nor mpv found")) {
          this.showGuide = true;
        }
      } else if (res) {
        this.error = null;
        if (Array.isArray(res.history)) {
          this.history = res.history;
        } else {
          this.loadHistory(cx);
        }
        setShared("pixel-hq.music", {
          ...res,
          history: Array.isArray(res.history) ? res.history : (this.history || curMusic.history || [])
        });
      } else {
        this.error = "Could not start audio player. Verify Python, ffplay or mpv is installed.";
        setShared("pixel-hq.music", {
          ...curMusic,
          playing: false,
          status: "error",
          title: "",
          url: cleanUrl,
          error: this.error,
          source: "direct",
          history: this.history && this.history.length > 0 ? this.history : (curMusic.history || [])
        });
      }
    } finally {
      this.busy = false;
      if (cx) cx.notify();
    }
  }

  async pause(cx) {
    const res = await runPlayer(["pause"], 4000);
    if (res) setShared("pixel-hq.music", res);
    cx.notify();
  }

  async resume(cx) {
    const res = await runPlayer(["resume"], 35000);
    if (res) setShared("pixel-hq.music", res);
    cx.notify();
  }

  volumeLevel() {
    return this.volumeTarget ?? shared(VOLUME_KEY) ?? this.depStatus?.volume ?? 100;
  }

  changeVolume(step, cx) {
    const current = this.volumeLevel();
    const target = Math.min(100, Math.max(0, current + step));
    if (current === target) return;
    this.volumeTarget = target;
    this.volumeError = null;
    cx.notify();
    if (this.volumeBusy) return;
    this.volumeBusy = true;
    cx.spawn((cx) => this.flushVolume(cx));
  }

  async flushVolume(cx) {
    try {
      let sent;
      do {
        sent = this.volumeTarget;
        const res = await runPlayer(["volume", String(sent)], 35000);
        if (Number.isInteger(res?.volume)) setShared(VOLUME_KEY, res.volume);
        if (!res || res.status === "error") {
          this.volumeError = res?.error || "Could not change the volume.";
          break;
        }
        if (res.playing) setShared("pixel-hq.music", res);
      } while (this.volumeTarget !== sent);
    } finally {
      this.volumeBusy = false;
      this.volumeTarget = null;
      cx.notify();
    }
  }

  renderVolume() {
    const level = this.volumeLevel();
    const button = (label, step, atLimit, title) =>
      h_flex()
        .id(step < 0 ? "btn-volume-down" : "btn-volume-up")
        .relative()
        .w(24)
        .h(24)
        .items_center()
        .justify_center()
        .children(box("#45475a", "#313244", "#11111b"))
        .text_size(13)
        .font_bold()
        .text_color(atLimit ? "#6c7086" : "#cdd6f4")
        .tooltip(title)
        .when(!atLimit, (el) =>
          el.cursor_pointer().hover((s) => s.text_color("#ffffff"))
            .on_click((_e, cx) => this.changeVolume(step, cx))
        )
        .child(label);

    return h_flex()
      .flex_shrink_0()
      .gap(4)
      .items_center()
      .child(div().text_size(8.5).font_bold().text_color("#a6adc8").child("VOL"))
      .child(button("−", -VOLUME_STEP, level === 0, "Decrease volume"))
      .child(
        h_flex()
          .gap(2)
          .children(Array.from({ length: 10 }, (_, index) =>
            div().w(5).h(10).bg(level > index * VOLUME_STEP ? "#89b4fa" : "#313244")
          ))
      )
      .child(button("+", VOLUME_STEP, level === 100, "Increase volume"))
      .child(div().w(30).text_size(9.5).font_bold().text_color("#cdd6f4").child(`${level}%`));
  }

  async stop(cx) {
    if (this.actionBusy) return;
    this.actionBusy = true;
    try {
      const res = await runPlayer(["stop"], 4000);
      if (res) setShared("pixel-hq.music", res);
      this.error = null;
      if (cx) cx.notify();
    } finally {
      this.actionBusy = false;
    }
  }

  async next(cx) {
    if (this.actionBusy) return;
    this.actionBusy = true;
    try {
      const res = await runPlayer(["next"], 20000);
      if (res) setShared("pixel-hq.music", res);
      if (cx) cx.notify();
    } finally {
      this.actionBusy = false;
    }
  }

  async prev(cx) {
    if (this.actionBusy) return;
    this.actionBusy = true;
    try {
      const res = await runPlayer(["prev"], 20000);
      if (res) setShared("pixel-hq.music", res);
      if (cx) cx.notify();
    } finally {
      this.actionBusy = false;
    }
  }

  renderSetupGuide(t) {
    const isWindows = this.guideTab === "windows";
    const isMac = this.guideTab === "macos";
    const isLinux = this.guideTab === "linux";

    const detectedPlatform = this.platform();
    const isCurrentOsTab = this.guideTab === detectedPlatform;

    const primaryCmd = isWindows
      ? "winget install Gyan.FFmpeg"
      : isMac
      ? "brew install python ffmpeg"
      : "sudo apt install ffmpeg";

    const pmLabel = isWindows ? "winget" : isMac ? "brew" : "apt";

    const setup = shared(SETUP_KEY);
    const isInstalling = Boolean(setup?.installing);
    const installMsg = setup?.logPath ? setup.msg : this.installMsg || setup?.msg;

    const copyBtn = (cmd, label) => {
      const isCopied = this.copiedCmd === cmd;
      return h_flex()
        .relative()
        .h(22)
        .px(8)
        .items_center()
        .children(box(isCopied ? "#a6e3a1" : "#45475a", isCopied ? "#a6e3a122" : "#313244", "#11111b"))
        .cursor_pointer()
        .hover((s) => s.text_color("#ffffff"))
        .on_click((_e, cx) => {
          cx.write_to_clipboard(cmd);
          this.copiedCmd = cmd;
          cx.notify();
          cx.timer.after(2000, () => {
            if (this.copiedCmd === cmd) {
              this.copiedCmd = null;
              cx.notify();
            }
          });
        })
        .child(
          div()
            .font_family(MONO)
            .font_bold()
            .text_size(9)
            .text_color(isCopied ? "#a6e3a1" : "#cdd6f4")
            .child(isCopied ? "COPIED" : label || "COPY"),
        );
    };

    const cmdBox = (cmd) =>
      h_flex()
        .w_full()
        .items_center()
        .justify_between()
        .p(6)
        .bg("#181825")
        .border_1()
        .border_color("#45475a")
        .child(div().font_family(MONO).text_size(11).text_color("#a6e3a1").child(cmd))
        .child(copyBtn(cmd));

    return v_flex()
      .track_focus(this.handle)
      .on_key_down((e, cx) => {
        if (e.key === "escape") {
          closeOverlay(props()?.overlay);
          cx.stop_propagation();
        }
      })
      .size_full()
      .min_h(0)
      .relative()
      .children(box("#45475a", "#181825", "#11111b"))
      .child(
        v_flex()
          .relative()
          .size_full()
          .p(12)
          .gap(10)
          .font_family(MONO)
          .text_color(t.foreground)
          .child(
            h_flex()
              .w_full()
              .pb(6)
              .border_b(1)
              .border_color("#313244")
              .items_center()
              .justify_between()
              .child(
                h_flex()
                  .gap(8)
                  .items_center()
                  .child(svg("mods/company-status/boombox.svg").size(15))
                  .child(
                    v_flex()
                      .gap(1)
                      .child(div().font_family(MONO).font_bold().text_size(12).text_color("#cdd6f4").child("AUDIO ENGINE SETUP"))
                      .child(div().text_size(9.5).text_color(t.dim).child("FFplay or MPV required for native audio streaming"))
                  )
              )
              .child(
                h_flex()
                  .relative()
                  .h(22)
                  .px(8)
                  .items_center()
                  .cursor_pointer()
                  .children(box("#45475a", "#313244", "#11111b"))
                  .hover((s) => s.text_color("#ffffff"))
                  .on_click(() => closeOverlay(props()?.overlay))
                  .child(
                    div()
                      .text_size(9.5)
                      .font_bold()
                      .font_family(MONO)
                      .text_color("#a6adc8")
                      .child("ESC"),
                  ),
              ),
          )
      .child(
        h_flex()
          .w_full()
          .p(3)
          .bg("#11111b")
          .border_1()
          .border_color("#313244")
          .gap(4)
          .child(
            h_flex()
              .flex_1()
              .h(28)
              .items_center()
              .justify_center()
              .when(isMac, (el) => el.bg("#313244").border_1().border_color("#cba6f7"))
              .cursor_pointer()
              .text_size(11)
              .font_semibold()
              .text_color(isMac ? "#cba6f7" : t.dim)
              .on_click((_e, cx) => {
                this.guideTab = "macos";
                cx.notify();
              })
              .child("macOS (brew)")
          )
          .child(
            h_flex()
              .flex_1()
              .h(28)
              .items_center()
              .justify_center()
              .when(isWindows, (el) => el.bg("#313244").border_1().border_color("#89b4fa"))
              .cursor_pointer()
              .text_size(11)
              .font_semibold()
              .text_color(isWindows ? "#89b4fa" : t.dim)
              .on_click((_e, cx) => {
                this.guideTab = "windows";
                cx.notify();
              })
              .child("Windows (winget)")
          )
          .child(
            h_flex()
              .flex_1()
              .h(28)
              .items_center()
              .justify_center()
              .when(isLinux, (el) => el.bg("#313244").border_1().border_color("#a6e3a1"))
              .cursor_pointer()
              .text_size(11)
              .font_semibold()
              .text_color(isLinux ? "#a6e3a1" : t.dim)
              .on_click((_e, cx) => {
                this.guideTab = "linux";
                cx.notify();
              })
              .child("Linux (apt / dnf)")
          )
      )
      .child(
        v_flex()
          .w_full()
          .flex_1()
          .p(12)
          .bg("#11111b")
          .border_1()
          .border_color("#313244")
          .gap(10)
          .when(isWindows, (el) =>
            el
              .child(
                v_flex()
                  .gap(4)
                  .child(div().font_bold().text_size(11.5).text_color("#89b4fa").child("1. Required: Audio Engine (Direct Streams & Radio)"))
                  .child(div().text_size(10.5).text_color(t.muted).child("Install FFmpeg (includes ffplay) via Windows Package Manager:"))
                  .child(cmdBox("winget install Gyan.FFmpeg"))
                  .child(div().text_size(9.5).text_color(t.dim).child("Or with Chocolatey: choco install ffmpeg · Or Scoop: scoop install ffmpeg"))
              )
              .child(
                v_flex()
                  .gap(4)
                  .child(div().font_bold().text_size(11.5).text_color("#cba6f7").child("2. Optional: Extractor (YouTube & SoundCloud)"))
                  .child(div().text_size(10.5).text_color(t.muted).child("yt-dlp is required only for extracting YouTube and SoundCloud streams:"))
                  .child(cmdBox("winget install yt-dlp"))
              )
          )
          .when(isMac, (el) =>
            el
              .child(
                v_flex()
                  .gap(4)
                  .child(div().font_bold().text_size(11.5).text_color("#cba6f7").child("1. Required: Audio Engine (Direct Streams & Radio)"))
                  .child(div().text_size(10.5).text_color(t.muted).child("Install Python and FFmpeg with Homebrew:"))
                  .child(cmdBox("brew install python ffmpeg"))
              )
              .child(
                v_flex()
                  .gap(4)
                  .child(div().font_bold().text_size(11.5).text_color("#89b4fa").child("2. Optional: Extractor (YouTube & SoundCloud)"))
                  .child(div().text_size(10.5).text_color(t.muted).child("Install yt-dlp via Homebrew:"))
                  .child(cmdBox("brew install yt-dlp"))
              )
          )
          .when(isLinux, (el) =>
            el
              .child(
                v_flex()
                  .gap(4)
                  .child(div().font_bold().text_size(11.5).text_color("#a6e3a1").child("1. Required: Audio Engine (Direct Streams & Radio)"))
                  .child(div().text_size(10.5).text_color(t.muted).child("Install FFmpeg via your system package manager:"))
                  .child(cmdBox("sudo apt install ffmpeg"))
                  .child(div().text_size(9.5).text_color(t.dim).child("Fedora: sudo dnf install ffmpeg · Arch: sudo pacman -S ffmpeg"))
              )
              .child(
                v_flex()
                  .gap(4)
                  .child(div().font_bold().text_size(11.5).text_color("#89b4fa").child("2. Optional: Extractor (YouTube & SoundCloud)"))
                  .child(div().text_size(10.5).text_color(t.muted).child("Install yt-dlp via pip or package manager:"))
                  .child(cmdBox("pip install yt-dlp"))
              )
          )
      )
      .child(
        v_flex()
          .w_full()
          .gap(8)
          .when(Boolean(installMsg), (el) =>
            el.child(
              v_flex()
                .w_full()
                .px(10)
                .py(6)
                .bg("#f9e2af22")
                .border_1()
                .border_color("#f9e2af44")
                .gap(6)
                .child(div().text_size(10.5).font_medium().text_color("#f9e2af").truncate().child(installMsg))
                .when(Boolean(setup?.logPath), (row) => row.child(this.renderInstallProgress(setup)))
            )
          )
          .child(
            h_flex()
              .w_full()
              .items_center()
              .justify_between()
              .child(
                h_flex()
                  .gap(6)
                  .items_center()
                  .child(
                    div()
                      .h(28)
                      .px(10)
                      .when(isCurrentOsTab, (el) =>
                        el
                          .bg(isInstalling ? "#45475a" : "#89b4fa")
                          .text_color(isInstalling ? "#cdd6f4" : "#11111b")
                          .cursor_pointer()
                          .hover((s) => s.opacity(0.88))
                          .on_click((_e, cx) => cx.spawn((cx) => this.runAutoInstall(this.guideTab, cx)))
                      )
                      .when(!isCurrentOsTab, (el) =>
                        el
                          .bg("#313244")
                          .border_1()
                          .border_color("#45475a")
                          .text_color(t.dim)
                          .tooltip(`Auto-install is only available on ${this.guideTab}`)
                      )
                      .flex()
                      .items_center()
                      .font_bold()
                      .text_size(11)
                      .child(isInstalling ? `⏳ Installing (${pmLabel})...` : `⚡ Auto-Install (${pmLabel})`)
                  )
                  .child(
                    div()
                      .h(28)
                      .px(9)
                      .when(isCurrentOsTab, (el) =>
                        el
                          .bg("#313244")
                          .border_1()
                          .border_color("#45475a")
                          .text_color("#cdd6f4")
                          .cursor_pointer()
                          .hover((s) => s.bg("#45475a"))
                          .on_click((_e, cx) => this.openTerminal(this.guideTab, cx))
                      )
                      .when(!isCurrentOsTab, (el) =>
                        el
                          .bg("#24273a")
                          .border_1()
                          .border_color("#313244")
                          .text_color(t.dim)
                      )
                      .flex()
                      .items_center()
                      .text_size(11)
                      .font_semibold()
                      .child("🖥️ Open Terminal")
                  )
                  .child(
                    div()
                      .h(28)
                      .px(9)
                      .bg("#313244")
                      .border_1()
                      .border_color("#45475a")
                      .cursor_pointer()
                      .flex()
                      .items_center()
                      .text_size(11)
                      .font_semibold()
                      .text_color("#cdd6f4")
                      .hover((s) => s.bg("#45475a"))
                      .on_click((_e, cx) => cx.spawn((cx) => this.checkDeps(cx)))
                      .child("🔄 Re-check")
                  )
              )
              .child(
                div()
                  .cursor_pointer()
                  .px(6)
                  .py(4)
                  .border_1()
                  .border_color("#313244")
                  .text_size(10.5)
                  .font_family(MONO)
                  .text_color(t.dim)
                  .hover((s) => s.text_color(t.foreground))
                  .on_click((_e, cx) => {
                    this.showGuide = false;
                    cx.notify();
                  })
                  .child("Skip →")
              )
          )
      )
  );
  }

  renderSearchResults(t, music) {
    const isPlaying = Boolean(music.playing);
    const results = Array.isArray(this.searchResults) ? this.searchResults : [];
    const sourceLabel = this.searchSource === "soundcloud" ? "SOUNDCLOUD" : "YOUTUBE";
    const headerText = this.searching
      ? `SEARCHING ${sourceLabel}...`
      : `SEARCH RESULTS (${results.length}) · ${sourceLabel}`;

    return v_flex()
      .flex_1()
      .min_h(0)
      .w_full()
      .gap(4)
      .child(
        h_flex()
          .w_full()
          .items_center()
          .justify_between()
          .child(
            div()
              .font_family(MONO)
              .text_size(9.5)
              .font_bold()
              .text_color("#89b4fa")
              .child(headerText)
          )
          .child(
            div()
              .id("btn-clear-search")
              .cursor_pointer()
              .px(5)
              .py(1)
              .bg("#313244")
              .border_1()
              .border_color("#45475a")
              .text_size(9)
              .font_family(MONO)
              .font_bold()
              .text_color("#a6adc8")
              .hover((s) => s.bg(t.hover))
              .on_click((_e, cx) => this.clearSearch(cx))
              .child("× CLEAR")
          )
      )
      .when(this.searching, (el) =>
        el.child(
          h_flex()
            .w_full()
            .p(12)
            .bg("#11111b")
            .border_1()
            .border_color("#313244")
            .items_center()
            .gap(8)
            .child(div().text_size(11).child("⏳"))
            .child(div().text_size(10.5).text_color("#cdd6f4").child(`Searching ${sourceLabel}...`))
        )
      )
      .when(!this.searching && results.length === 0, (el) =>
        el.child(
          h_flex()
            .w_full()
            .p(12)
            .bg("#11111b")
            .border_1()
            .border_color("#313244")
            .items_center()
            .child(
              div()
                .text_size(10.5)
                .text_color(t.dim)
                .child("No songs found. Try another keyword or switch YT / SC.")
            )
        )
      )
      .when(!this.searching && results.length > 0, (el) =>
        el.child(
          v_flex()
            .id("search-results-list")
            .flex_1()
            .min_h(0)
            .min_w(0)
            .w_full()
            .gap(4)
            .overflow_y_scrollbar()
            .children(
              results.map((item, idx) => {
                const active = music.url === item.url;
                const selected = this.selectedSearchIdx === idx;
                const isSc = item.source === "soundcloud";
                const badgeText = isSc ? "SC" : "YT";
                const badgeColor = isSc ? "#fab387" : "#f38ba8";
                const subtitle = item.uploader || (isSc ? "SoundCloud" : "YouTube");
                const durText = item.isLive ? "LIVE" : item.duration > 0 ? formatTime(item.duration) : "";

                return h_flex()
                  .id(`search-row-${idx}-${item.id}`)
                  .w_full()
                  .h(38)
                  .px(8)
                  .gap(7)
                  .items_center()
                  .justify_between()
                  .bg(active ? "#313244" : selected ? "#26283a" : "#11111b")
                  .border_1()
                  .border_color(active ? "#89b4fa" : selected ? "#cba6f7" : "#313244")
                  .cursor_pointer()
                  .hover((s) => s.border_color("#89b4fa"))
                  .on_click((_e, cx) => {
                    this.selectedSearchIdx = idx;
                    this.play(item.url, item.title, cx);
                  })
                  .child(
                    h_flex()
                      .gap(6)
                      .items_center()
                      .min_w(0)
                      .flex_1()
                      .child(
                        div()
                          .px(4)
                          .py(0.5)
                          .flex_shrink_0()
                          .bg(`${badgeColor}22`)
                          .border_1()
                          .border_color(`${badgeColor}55`)
                          .text_size(8)
                          .font_family(MONO)
                          .font_bold()
                          .text_color(badgeColor)
                          .child(badgeText)
                      )
                      .child(
                        v_flex()
                          .gap(1)
                          .min_w(0)
                          .flex_1()
                          .child(
                            div()
                              .font_bold()
                              .text_size(10.5)
                              .text_color(active ? "#89b4fa" : selected ? "#ffffff" : t.foreground)
                              .truncate()
                              .child(item.title)
                          )
                          .child(
                            div()
                              .text_size(8.5)
                              .font_family(MONO)
                              .text_color(t.dim)
                              .truncate()
                              .child(subtitle)
                          )
                      )
                  )
                  .child(
                    h_flex()
                      .gap(6)
                      .items_center()
                      .flex_shrink_0()
                      .when(Boolean(durText), (right) =>
                        right.child(
                          div()
                            .px(4)
                            .py(0.5)
                            .bg(item.isLive ? "#f38ba822" : "#181825")
                            .border_1()
                            .border_color(item.isLive ? "#f38ba855" : "#313244")
                            .text_size(8)
                            .font_family(MONO)
                            .font_bold()
                            .text_color(item.isLive ? "#f38ba8" : t.dim)
                            .child(durText)
                        )
                      )
                      .child(
                        div()
                          .px(5)
                          .py(1)
                          .bg(active && isPlaying ? "#a6e3a122" : "#181825")
                          .border_1()
                          .border_color(active && isPlaying ? "#a6e3a1" : "#313244")
                          .text_size(8.5)
                          .font_family(MONO)
                          .font_bold()
                          .text_color(active && isPlaying ? "#a6e3a1" : "#cdd6f4")
                          .child(active && isPlaying ? "● PLAYING" : "▶ PLAY")
                      )
                  );
              })
            )
        )
      );
  }

  render() {
    const t = theme();
    if (this.showGuide && (!this.depStatus || !this.depStatus.has_player)) {
      return this.renderSetupGuide(t);
    }

    const setup = shared(SETUP_KEY);
    const installMsg = setup?.logPath ? setup.msg : this.installMsg || setup?.msg;
    const music = shared("pixel-hq.music") ?? { playing: false, status: "idle", title: "", url: "" };
    const isPlaying = Boolean(music.playing);
    const isBuffering = music.status === "buffering" || this.busy;
    const isPaused = music.status === "paused";
    const currentTitle = music.title || (isPlaying ? "Audio Stream" : "No stream playing");

    const nowSec = Math.floor(Date.now() / 1000);
    const pauseElapsed = Number(music.elapsed || 0);
    const liveElapsed = isPlaying && music.startTime
      ? pauseElapsed + Math.max(0, nowSec - music.startTime)
      : Number(music.currentElapsed || pauseElapsed);
    const dur = Number(music.duration || 0);
    const percent = dur > 0 ? Math.min(100, Math.max(0, Math.round((liveElapsed / dur) * 100))) : 0;

    const missingPlayer = Boolean(this.depStatus && !this.depStatus.has_player);
    const missingYtDlp = Boolean(this.depStatus && !this.depStatus.has_ytdlp);
    const rawError = this.error || this.searchError || music.error;
    const isStalePlayerError = Boolean(this.depStatus?.has_player && rawError && rawError.includes("Neither ffplay nor mpv"));
    const isStaleYtDlpError = Boolean(this.depStatus?.has_ytdlp && rawError && rawError.includes("yt-dlp"));
    const activeError = this.volumeError || ((isStalePlayerError || isStaleYtDlpError) ? null : rawError);
    const isMusicHidden = isMusicBoxHidden();
    const inputVal = this.urlInput?.value?.()?.trim() || "";
    const isUrlInput = Boolean(normalizePlayableUrl(inputVal));
    const showSearchPanel = this.searching || this.searchResults !== null;
    const actionLabel = this.searching
      ? "SEARCHING..."
      : this.busy
      ? "STARTING..."
      : isUrlInput || !inputVal
      ? "▶ PLAY"
      : "🔍 SEARCH";
    const actionDisabled = this.searching || this.busy;

    return v_flex()
      .track_focus(this.handle)
      .on_key_down((e, cx) => {
        if (e.key === "escape") {
          closeOverlay(props()?.overlay);
          cx.stop_propagation();
          return;
        }
        const list = this.searchResults;
        if (Array.isArray(list) && list.length > 0) {
          if (e.key === "down" || e.key === "arrow_down") {
            this.selectedSearchIdx = (this.selectedSearchIdx + 1) % list.length;
            cx.stop_propagation();
            cx.notify();
            return;
          }
          if (e.key === "up" || e.key === "arrow_up") {
            this.selectedSearchIdx = this.selectedSearchIdx <= 0 ? list.length - 1 : this.selectedSearchIdx - 1;
            cx.stop_propagation();
            cx.notify();
            return;
          }
        }
      })
      .size_full()
      .min_h(0)
      .relative()
      .children(box("#45475a", "#181825", "#11111b"))
      .child(
        v_flex()
          .relative()
          .size_full()
          .min_h(0)
          .p(12)
          .gap(8)
          .font_family(MONO)
          .text_color(t.foreground)
          .child(
            h_flex()
              .w_full()
              .pb(6)
              .border_b(1)
              .border_color("#313244")
              .items_center()
              .justify_between()
              .child(
                h_flex()
                  .gap(8)
                  .items_center()
                  .child(svg("mods/company-status/boombox.svg").size(15))
                  .child(div().font_family(MONO).font_bold().text_size(12).text_color("#89b4fa").child("PIXEL MUSICBOX"))
                  .child(
                    div()
                      .px(5)
                      .py(1)
                      .bg("#313244")
                      .border_1()
                      .border_color("#45475a")
                      .text_size(9)
                      .font_family(MONO)
                      .text_color("#a6adc8")
                      .child("AUDIO ONLY")
                  )
                  .when(missingPlayer, (el) =>
                    el.child(
                      div()
                        .px(5)
                        .py(1)
                        .bg("#f38ba833")
                        .border_1()
                        .border_color("#f38ba866")
                        .text_size(9)
                        .font_family(MONO)
                        .text_color("#f38ba8")
                        .cursor_pointer()
                        .hover((s) => s.bg("#f38ba855"))
                        .on_click((_e, cx) => {
                          this.showGuide = true;
                          cx.notify();
                        })
                        .child("⚠️ SETUP GUIDE")
                    )
                  )
              )
              .child(
                h_flex()
                  .gap(6)
                  .items_center()
                  .child(
                    div()
                      .id("btn-toggle-status-bar")
                      .cursor_pointer()
                      .px(6)
                      .py(2)
                      .border_1()
                      .border_color("#45475a")
                      .text_size(9.5)
                      .font_family(MONO)
                      .font_bold()
                      .bg(isMusicHidden ? "#45475a" : "#313244")
                      .text_color(isMusicHidden ? "#f9e2af" : t.dim)
                      .hover((s) => s.bg(t.hover).text_color(t.foreground))
                      .tooltip(isMusicHidden ? "Show on status bar" : "Hide MusicBox from status bar")
                      .on_click((_e, cx) => {
                        const nextVal = !isMusicBoxHidden();
                        try {
                          if (nextVal) {
                            localStorage.setItem("pixel-hq.musicbox.hidden", "true");
                          } else {
                            localStorage.removeItem("pixel-hq.musicbox.hidden");
                          }
                        } catch {}
                        setShared("pixel-hq.musicbox.hidden", nextVal);
                        cx.spawn(async () => {
                          await syncSettingsVisibility(nextVal);
                        });
                        cx.notify();
                      })
                      .child(isMusicHidden ? "STATUS: HIDDEN" : "STATUS: SHOWN")
                  )
                  .child(
                    h_flex()
                      .relative()
                      .h(22)
                      .px(8)
                      .pt(2)
                      .pb(4)
                      .items_center()
                      .cursor_pointer()
                      .children(box("#45475a", "#313244", "#11111b"))
                      .hover((s) => s.text_color("#ffffff"))
                      .on_click(() => closeOverlay(props()?.overlay))
                      .child(
                        div()
                          .text_size(9.5)
                          .font_family(MONO)
                          .font_bold()
                          .text_color("#a6adc8")
                          .child("ESC"),
                      ),
                  )
              )
          )
      .when(isMusicHidden, (el) =>
        el.child(
          h_flex()
            .w_full()
            .px(8)
            .py(3)
            .bg("#f9e2af15")
            .border_1()
            .border_color("#f9e2af33")
            .items_center()
            .gap(6)
            .child(div().text_size(10).child("💡"))
            .child(div().text_size(9.5).text_color("#f9e2af").child("MusicBox hidden from status bar. Reopen with Ctrl + Shift + M"))
        )
      )
      .child(
        v_flex()
          .gap(5)
          .w_full()
          .child(
            h_flex()
              .w_full()
              .gap(6)
              .items_center()
              .child(
                div()
                  .flex_1()
                  .min_w(0)
                  .h(28)
                  .px(7)
                  .flex()
                  .items_center()
                  .bg("#11111b")
                  .border_1()
                  .border_color("#313244")
                  .child(Input.new(this.urlInput).font_family(MONO).text_size(11).size_full().text_color(t.foreground))
              )
              .child(
                h_flex()
                  .gap(2)
                  .items_center()
                  .flex_shrink_0()
                  .children(
                    ["youtube", "soundcloud"].map((src) => {
                      const active = this.searchSource === src;
                      const label = src === "youtube" ? "YT" : "SC";
                      const accent = src === "youtube" ? "#f38ba8" : "#fab387";
                      return h_flex()
                        .id(`btn-source-${src}`)
                        .h(28)
                        .px(7)
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .bg(active ? `${accent}22` : "#11111b")
                        .border_1()
                        .border_color(active ? accent : "#313244")
                        .text_size(9.5)
                        .font_family(MONO)
                        .font_bold()
                        .text_color(active ? accent : "#6c7086")
                        .hover((s) => s.text_color("#cdd6f4").border_color(accent))
                        .tooltip(src === "youtube" ? "YouTube" : "SoundCloud")
                        .on_click((_e, cx) => this.setSearchSource(src, cx))
                        .child(label);
                    })
                  )
              )
              .child(
                h_flex()
                  .id("btn-play-custom")
                  .relative()
                  .h(28)
                  .px(10)
                  .flex_shrink_0()
                  .items_center()
                  .cursor_pointer()
                  .children(box(actionDisabled ? "#45475a" : "#89b4fa", actionDisabled ? "#313244" : "#89b4fa", "#11111b"))
                  .hover((s) => s.opacity(0.88))
                  .on_click((_e, cx) => this.submitInput(cx))
                  .child(
                    div()
                      .font_bold()
                      .font_family(MONO)
                      .text_size(10)
                      .text_color(actionDisabled ? "#cdd6f4" : "#11111b")
                      .child(actionLabel),
                  ),
              )
          )
      )
      .when(Boolean(this.installSuccess), (el) =>
        el.child(
          h_flex()
            .w_full()
            .px(8)
            .py(5)
            .bg("#a6e3a122")
            .border_1()
            .border_color("#a6e3a155")
            .gap(6)
            .items_center()
            .child(div().text_size(10).child("✓"))
            .child(div().font_bold().text_size(10).text_color("#a6e3a1").child(this.installSuccess))
        )
      )
      .when(Boolean(activeError || this.installing), (el) =>
        el.child(
          v_flex()
            .w_full()
            .px(8)
            .py(6)
            .bg(this.installing ? "#f9e2af1a" : "#f38ba822")
            .border_1()
            .border_color(this.installing ? "#f9e2af44" : "#f38ba855")
            .gap(4)
            .child(
              h_flex()
                .gap(6)
                .items_center()
                .child(div().text_size(10).child(this.installing ? "⏳" : "⚠️"))
                .child(div().font_bold().text_size(10.5).text_color(this.installing ? "#f9e2af" : "#f38ba8").child(this.installing ? "INSTALLING AUDIO EXTRACTOR..." : this.searchError && !this.error && !music.error ? "SEARCH NOTICE" : "AUDIO PLAYER ERROR"))
                .child(div().flex_1())
                .when(Boolean((activeError && activeError.includes("yt-dlp")) || this.installing), (headEl) =>
                  headEl.child(
                    div()
                      .when(this.installing, (b) =>
                        b
                          .px(6)
                          .py(1)
                          .bg("#313244")
                          .border_1()
                          .border_color("#45475a")
                          .text_size(9.5)
                          .font_bold()
                          .text_color("#f9e2af")
                          .child("INSTALLING...")
                      )
                      .when(!this.installing, (b) =>
                        b
                          .cursor_pointer()
                          .px(6)
                          .py(1)
                          .bg("#89b4fa22")
                          .border_1()
                          .border_color("#89b4fa55")
                          .text_size(9.5)
                          .font_bold()
                          .text_color("#89b4fa")
                          .hover((s) => s.bg("#89b4fa44"))
                          .on_click((_e, cx) => cx.spawn((cx) => this.installYtDlpOnly(cx)))
                          .child("⚡ INSTALL YT-DLP")
                      )
                  )
                )
                .when(missingPlayer && !this.installing, (headEl) =>
                  headEl.child(
                    div()
                      .cursor_pointer()
                      .px(6)
                      .py(1)
                      .bg("#f38ba833")
                      .border_1()
                      .border_color("#f38ba866")
                      .text_size(9.5)
                      .font_bold()
                      .text_color("#f38ba8")
                      .hover((s) => s.bg("#f38ba855"))
                      .on_click((_e, cx) => {
                        this.showGuide = true;
                        cx.notify();
                      })
                      .child("SETUP GUIDE →")
                  )
                )
            )
            .when(this.installing, (bodyEl) =>
              bodyEl.child(
                v_flex()
                  .w_full()
                  .gap(3)
                  .child(div().text_size(10).text_color("#f9e2af").child(installMsg || "Installing yt-dlp..."))
                  .when(Boolean(setup?.logPath), (row) => row.child(this.renderInstallProgress(setup)))
              )
            )
            .when(!this.installing, (bodyEl) =>
              bodyEl.child(div().text_size(10).text_color("#eba0ac").child(activeError || ""))
            )
        )
      )
      .child(
        v_flex()
          .w_full()
          .p(8)
          .bg("#0a0e14")
          .border_1()
          .border_color("#24273a")
          .gap(6)
          .child(
            h_flex()
              .w_full()
              .items_center()
              .justify_between()
              .child(
                h_flex()
                  .gap(6)
                  .items_center()
                  .child(
                    div()
                      .font_family(MONO)
                      .text_size(10)
                      .font_bold()
                      .text_color("#585b70")
                      .child("(◎) ══════════ (◎)")
                  )
              )
              .child(
                div()
                  .px(6)
                  .py(1)
                  .border_1()
                  .border_color(
                    isPlaying
                      ? "#a6e3a1"
                      : isBuffering
                      ? "#f9e2af"
                      : isPaused
                      ? "#cba6f7"
                      : "#313244"
                  )
                  .text_size(8.5)
                  .font_family(MONO)
                  .font_bold()
                  .bg(
                    isPlaying
                      ? "#a6e3a122"
                      : isBuffering
                      ? "#f9e2af22"
                      : isPaused
                      ? "#cba6f722"
                      : "#181825"
                  )
                  .text_color(
                    isPlaying
                      ? "#a6e3a1"
                      : isBuffering
                      ? "#f9e2af"
                      : isPaused
                      ? "#cba6f7"
                      : "#6c7086"
                  )
                  .child(
                    isPlaying
                      ? "● PLAYING [STEREO]"
                      : isBuffering
                      ? "⏳ BUFFERING..."
                      : isPaused
                      ? "⏸ PAUSED"
                      : "■ STANDBY"
                  )
              )
          )
          .child(
            v_flex()
              .w_full()
              .gap(1)
              .child(div().text_size(8.5).font_bold().font_family(MONO).text_color(isPlaying ? "#a6e3a1" : t.dim).child("AUDIO OUTPUT // DECK A"))
              .child(div().font_bold().font_family(MONO).text_size(11.5).text_color(isPlaying ? "#a6e3a1" : "#cdd6f4").truncate().child(currentTitle))
          )
          .child(
            v_flex()
              .w_full()
              .gap(4)
              .child(
                div()
                  .w_full()
                  .h(6)
                  .bg("#11111b")
                  .border_1()
                  .border_color("#313244")
                  .overflow_hidden()
                  .child(
                    div()
                      .h_full()
                      .bg(isPlaying ? "#a6e3a1" : "#585b70")
                      .w(`${Math.max(2, percent)}%`)
                  )
              )
              .child(
                h_flex()
                  .w_full()
                  .items_center()
                  .justify_between()
                  .child(
                    h_flex()
                      .gap(6)
                      .items_center()
                      .child(
                        div()
                          .text_size(9)
                          .font_family(MONO)
                          .font_bold()
                          .text_color(isPlaying ? "#a6e3a1" : t.dim)
                          .child(
                            dur > 0
                              ? `TAPE TIME: ${formatTime(liveElapsed)} / ${formatTime(dur)}`
                              : `LIVE STREAM: ${formatTime(liveElapsed)}`
                          )
                      )
                  )
                  .child(
                    h_flex()
                      .gap(2)
                      .items_center()
                      .children(
                        [3, 5, 8, 12, 10, 6, 9, 11, 7, 4].map((h, idx) =>
                          div()
                            .w(2)
                            .h(isPlaying ? h : 2)
                            .bg(isPlaying ? (idx > 7 ? "#f38ba8" : idx > 5 ? "#f9e2af" : "#a6e3a1") : "#313244")
                        )
                      )
                  )
              )
          )
          .child(
            h_flex()
              .gap(6)
              .items_center()
              .pt(2)
              .when(isPlaying || isPaused, (el) =>
                el.child(
                  h_flex()
                    .relative()
                    .h(24)
                    .px(8)
                    .items_center()
                    .cursor_pointer()
                    .children(box("#45475a", "#313244", "#11111b"))
                    .hover((s) => s.text_color("#ffffff"))
                    .tooltip("Previous track / station")
                    .on_click((_e, cx) => this.prev(cx))
                    .child(
                      div()
                        .text_size(9.5)
                        .font_family(MONO)
                        .font_bold()
                        .text_color("#cdd6f4")
                        .child("⏮ PREV"),
                    ),
                ),
              )
              .when(isPlaying, (el) =>
                el.child(
                  h_flex()
                    .relative()
                    .h(24)
                    .px(9)
                    .items_center()
                    .cursor_pointer()
                    .children(box("#45475a", "#313244", "#11111b"))
                    .hover((s) => s.text_color("#ffffff"))
                    .on_click((_e, cx) => this.pause(cx))
                    .child(
                      div()
                        .text_size(9.5)
                        .font_family(MONO)
                        .font_bold()
                        .text_color("#cdd6f4")
                        .child("⏸ PAUSE"),
                    ),
                ),
              )
              .when(isPaused, (el) =>
                el.child(
                  h_flex()
                    .relative()
                    .h(24)
                    .px(9)
                    .items_center()
                    .cursor_pointer()
                    .children(box("#a6e3a1", "#a6e3a122", "#11111b"))
                    .hover((s) => s.text_color("#ffffff"))
                    .on_click((_e, cx) => this.resume(cx))
                    .child(
                      div()
                        .text_size(9.5)
                        .font_family(MONO)
                        .font_bold()
                        .text_color("#a6e3a1")
                        .child("▶ RESUME"),
                    ),
                ),
              )
              .when(isPlaying || isPaused || isBuffering, (el) =>
                el.child(
                  h_flex()
                    .relative()
                    .h(24)
                    .px(9)
                    .items_center()
                    .cursor_pointer()
                    .children(box("#f38ba8", "#f38ba822", "#11111b"))
                    .hover((s) => s.text_color("#ffffff"))
                    .on_click((_e, cx) => this.stop(cx))
                    .child(
                      div()
                        .text_size(9.5)
                        .font_family(MONO)
                        .font_bold()
                        .text_color("#f38ba8")
                        .child("⏹ STOP"),
                    ),
                ),
              )
              .when(isPlaying || isPaused, (el) =>
                el.child(
                  h_flex()
                    .relative()
                    .h(24)
                    .px(8)
                    .items_center()
                    .cursor_pointer()
                    .children(box("#45475a", "#313244", "#11111b"))
                    .hover((s) => s.text_color("#ffffff"))
                    .tooltip("Next track / station")
                    .on_click((_e, cx) => this.next(cx))
                    .child(
                      div()
                        .text_size(9.5)
                        .font_family(MONO)
                        .font_bold()
                        .text_color("#cdd6f4")
                        .child("⏭ NEXT"),
                    ),
                ),
              )
              .child(div().flex_1())
              .child(this.renderVolume())
          )
      )
      .when(showSearchPanel, (el) => el.child(this.renderSearchResults(t, music)))
      .when(!showSearchPanel && Boolean(this.history && this.history.length > 0), (el) =>
        el.child(
          v_flex()
            .gap(4)
            .w_full()
            .child(
              h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .child(
                  div()
                    .font_family(MONO)
                    .text_size(9.5)
                    .font_bold()
                    .text_color(t.dim)
                    .child(`RECENTLY PLAYED (${this.history.length})`)
                )
                .child(
                  div()
                    .cursor_pointer()
                    .px(5)
                    .py(1)
                    .bg("#313244")
                    .border_1()
                    .border_color("#45475a")
                    .text_size(9)
                    .font_family(MONO)
                    .font_bold()
                    .text_color("#a6adc8")
                    .hover((s) => s.bg(t.hover))
                    .on_click((_e, cx) => this.clearHistory(cx))
                    .child("× CLEAR")
                )
            )
            .child(
              v_flex()
                .w_full()
                .gap(3)
                .max_h(120)
                .overflow_y_scrollbar()
                .children(
                  this.history.map((h) => {
                    const active = music.url === h.url;
                    const isMedia = h.url.includes("youtube.com") || h.url.includes("youtu.be") || h.url.includes("soundcloud.com");
                    const icon = isMedia ? "🎬" : "📻";
                    const badgeText = h.url.includes("soundcloud") ? "SOUNDCLOUD" : isMedia ? "YOUTUBE" : "DIRECT";
                    const badgeColor = isMedia ? "#f38ba8" : "#89b4fa";

                    return h_flex()
                      .id(h.url)
                      .w_full()
                      .h(32)
                      .px(8)
                      .gap(7)
                      .items_center()
                      .justify_between()
                      .bg(active ? "#313244" : "#11111b")
                      .border_1()
                      .border_color(active ? "#89b4fa" : "#313244")
                      .cursor_pointer()
                      .hover((s) => s.border_color("#89b4fa"))
                      .on_click((_e, cx) => {
                        this.urlInput.set_value(h.url);
                        this.play(h.url, isMedia ? null : h.title, cx);
                      })
                      .child(
                        h_flex()
                          .gap(6)
                          .items_center()
                          .min_w(0)
                          .flex_1()
                          .child(
                            div()
                              .px(4)
                              .py(0.5)
                              .bg(`${badgeColor}22`)
                              .border_1()
                              .border_color(`${badgeColor}55`)
                              .text_size(8)
                              .font_family(MONO)
                              .font_bold()
                              .text_color(badgeColor)
                              .child(`${icon} ${badgeText}`)
                          )
                          .child(
                            v_flex()
                              .gap(1)
                              .min_w(0)
                              .flex_1()
                              .child(
                                div()
                                  .font_bold()
                                  .text_size(10.5)
                                  .text_color(active ? "#89b4fa" : t.foreground)
                                  .truncate()
                                  .child(h.title || h.url)
                              )
                              .child(
                                div()
                                  .text_size(8.5)
                                  .font_family(MONO)
                                  .text_color(t.dim)
                                  .truncate()
                                  .child(h.url)
                              )
                          )
                      )
                      .child(
                        div()
                          .px(5)
                          .py(1)
                          .bg(active && isPlaying ? "#a6e3a122" : "#181825")
                          .border_1()
                          .border_color(active && isPlaying ? "#a6e3a1" : "#313244")
                          .text_size(8.5)
                          .font_family(MONO)
                          .font_bold()
                          .text_color(active && isPlaying ? "#a6e3a1" : "#cdd6f4")
                          .child(active && isPlaying ? "● PLAYING" : "▶ PLAY")
                      );
                  })
                )
            )
        )
      )
      .when(!showSearchPanel, (el) =>
        el.child(
          v_flex()
            .gap(5)
            .w_full()
            .child(
              h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .child(
                  div()
                    .font_family(MONO)
                    .text_size(9.5)
                    .font_bold()
                    .text_color("#89b4fa")
                    .child("■ SYNTHESIZER SOUND BANKS // DIRECT STREAM ■")
                )
            )
            .children(
              PRESETS.map((p, idx) => {
                const active = music.url === p.url;
                return h_flex()
                  .id(p.id)
                  .w_full()
                  .h(32)
                  .px(8)
                  .gap(8)
                  .items_center()
                  .justify_between()
                  .bg(active ? "#313244" : "#11111b")
                  .border_1()
                  .border_color(active ? "#89b4fa" : "#313244")
                  .cursor_pointer()
                  .hover((s) => s.border_color(active ? "#89b4fa" : "#585b70"))
                  .on_click((_e, cx) => this.play(p.url, p.title, cx))
                  .child(
                    h_flex()
                      .gap(8)
                      .items_center()
                      .min_w(0)
                      .child(
                        div()
                          .px(4)
                          .py(1)
                          .bg(active ? "#89b4fa33" : "#181825")
                          .border_1()
                          .border_color(active ? "#89b4fa" : "#45475a")
                          .font_family(MONO)
                          .font_bold()
                          .text_size(8.5)
                          .text_color(active ? "#89b4fa" : "#a6adc8")
                          .child(`0${idx + 1}`)
                      )
                      .when(active, (el) => el.child(div().font_family(MONO).font_bold().text_size(10).text_color("#89b4fa").child("▶")))
                      .child(div().font_bold().font_family(MONO).text_size(10.5).text_color(active ? "#89b4fa" : t.foreground).truncate().child(p.title))
                      .child(div().text_size(9).font_family(MONO).text_color(t.dim).child(`· ${p.desc}`))
                  )
                  .child(
                    div()
                      .px(6)
                      .py(1.5)
                      .bg(active ? "#89b4fa22" : "#181825")
                      .border_1()
                      .border_color(active ? "#89b4fa" : "#313244")
                      .text_size(8.5)
                      .font_family(MONO)
                      .font_bold()
                      .text_color(active ? "#89b4fa" : "#6c7086")
                      .child(active && isPlaying ? "● ON AIR" : p.tag)
                  );
              })
            )
        )
      )
  );
  }
}
