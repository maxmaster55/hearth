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

function close() {
  if (!current) return;
  current.observer.disconnect();
  current.socket.close();
  current.term.dispose();
  current = undefined;
}

// Opens a shell in `element`: on the host when `container` is empty.
async function open(element, container) {
  close();
  element.textContent = "";
  try {
    await load();
  } catch (error) {
    element.textContent = "The terminal could not load: " + error.message;
    return;
  }
  const styles = getComputedStyle(document.documentElement);
  const color = (name) => styles.getPropertyValue(name).trim();
  const term = new Terminal({
    cursorBlink: true,
    fontFamily: 'ui-monospace, "DejaVu Sans Mono", Menlo, Consolas, monospace',
    fontSize: 14,
    theme: { background: "#0f1416", foreground: "#dee3e5", cursor: color("--pc") || "#a9edff" },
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
