// The terminal page's glue: xterm.js on one side, hearthd's /ws/term on the
// other. Loaded on demand, so the vendored library costs nothing until the
// Terminal page is opened. The Rust frontend calls window.hearthTerm.

let loading;
function load() {
  loading ??= new Promise((resolve, reject) => {
    const css = document.createElement("link");
    css.rel = "stylesheet";
    css.href = "vendor/xterm.css";
    document.head.append(css);
    const next = (src, then) => {
      const script = document.createElement("script");
      script.src = src;
      script.onload = then;
      script.onerror = () => reject(new Error("could not load " + src));
      document.head.append(script);
    };
    next("vendor/xterm.js", () => next("vendor/addon-fit.js", resolve));
  });
  return loading;
}

let current;

// Counts opens and closes, so an open that was still loading xterm can tell
// it was overtaken and must not attach a second terminal or shell.
let generation = 0;

function close() {
  generation++;
  if (!current) return;
  current.observer.disconnect();
  // Its "session ended" line would be written to a disposed terminal.
  current.socket.onclose = null;
  current.socket.close();
  current.term.dispose();
  current = undefined;
}

// Opens a shell in `element`: on the host when `container` is empty.
async function open(element, container) {
  close();
  const mine = generation;
  element.textContent = "";
  try {
    await load();
  } catch (error) {
    if (mine === generation) element.textContent = "The terminal could not load: " + error.message;
    return;
  }
  if (mine !== generation) return;
  const styles = getComputedStyle(document.documentElement);
  const color = (name) => styles.getPropertyValue(name).trim();
  const term = new Terminal({
    cursorBlink: true,
    fontFamily: 'ui-monospace, "DejaVu Sans Mono", Menlo, Consolas, monospace',
    fontSize: 14,
    theme: { background: color("--term") || "#0f1416", foreground: "#dee3e5", cursor: color("--cursor") || "#a9edff", cursorAccent: color("--term") || "#0f1416" },
  });
  const fit = new FitAddon.FitAddon();
  term.loadAddon(fit);
  term.open(element);
  fit.fit();

  const scheme = location.protocol === "https:" ? "wss" : "ws";
  const socket = new WebSocket(`${scheme}://${location.host}/ws/term?container=${encodeURIComponent(container)}`);
  socket.binaryType = "arraybuffer";
  const resize = () => {
    fit.fit();
    if (socket.readyState === WebSocket.OPEN) socket.send(JSON.stringify({ cols: term.cols, rows: term.rows }));
  };
  const encoder = new TextEncoder();
  socket.onopen = () => {
    resize();
    term.focus();
  };
  socket.onmessage = (event) => term.write(new Uint8Array(event.data));
  socket.onclose = () => term.write("\r\n\x1b[2mThe session ended. Choose where to connect to start another.\x1b[0m\r\n");
  term.onData((data) => socket.readyState === WebSocket.OPEN && socket.send(encoder.encode(data)));
  const observer = new ResizeObserver(resize);
  observer.observe(element);
  current = { term, socket, observer };
}

window.hearthTerm = { open, close };
