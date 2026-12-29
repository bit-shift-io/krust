#!/usr/bin/env -S deno run -A
// Browser checks for the page: a krust server on its own port and config, a
// headless Firefox driven over WebDriver BiDi, and the real page in it.
//
//     cargo build && deno run -A client/res/browser-check.ts [name filter]
//
// KRUST_CHECK_PORT (3997), KRUST_CHECK_DEBUG_PORT (9336) and KRUST_CHECK_BIN
// override the defaults. Only the processes started here are stopped.
//
// The preload script and the page functions are untyped browser code.
// deno-lint-ignore-file no-explicit-any no-window no-window-prefix require-await
/// <reference lib="deno.ns" />
/// <reference lib="dom" />
/// <reference lib="dom.iterable" />

const PORT = Number(Deno.env.get("KRUST_CHECK_PORT") ?? 3997);
const DEBUG_PORT = Number(Deno.env.get("KRUST_CHECK_DEBUG_PORT") ?? 9336);
const ROOT = new URL("../..", import.meta.url).pathname;
const BIN = Deno.env.get("KRUST_CHECK_BIN") ?? ROOT + "target/debug/krust";
const BASE = `http://127.0.0.1:${PORT}`;
const FILTER = Deno.args[0] ?? "";

// --- processes -------------------------------------------------------------

const tmp = await Deno.makeTempDir({ prefix: "krust-check-" });
const children: Deno.ChildProcess[] = [];

// The framing page stands in for Grit, on an origin of its own.
const parent = Deno.serve({ hostname: "127.0.0.1", port: 0, onListen() {} }, (req) => {
  const src = new URL(req.url).searchParams.get("src")!;
  return new Response(`<!doctype html><iframe src="${src}" style="width:600px;height:400px"></iframe>`, {
    headers: { "content-type": "text/html" },
  });
});
const PARENT = `http://127.0.0.1:${(parent.addr as Deno.NetAddr).port}`;

// A shell that prints only when asked to, so tests own the screen.
const shell = `${tmp}/shell.sh`;
await Deno.writeTextFile(
  shell,
  `#!/bin/sh
stty -echo
while IFS= read -r line; do
  case $line in
    exit) exit ;;
    "say "*) printf '%s\\r\\n' "\${line#say }" ;;
  esac
done
`,
);
await Deno.chmod(shell, 0o755);
await Deno.mkdir(`${tmp}/config/bitshift/krust`, { recursive: true });
await Deno.writeTextFile(
  `${tmp}/config/bitshift/krust/config.json`,
  JSON.stringify({ port: PORT, allowed_origins: [PARENT] }),
);

function portFree(port: number) {
  try {
    Deno.listen({ hostname: "127.0.0.1", port }).close();
  } catch {
    throw new Error(`port ${port} is in use`);
  }
}
portFree(PORT);
portFree(DEBUG_PORT);

children.push(
  new Deno.Command(BIN, {
    env: { XDG_CONFIG_HOME: `${tmp}/config`, SHELL: shell },
    stdout: "null",
    stderr: "null",
  }).spawn(),
);
await Deno.mkdir(`${tmp}/profile`);
await Deno.writeTextFile(
  `${tmp}/profile/user.js`,
  [
    ["dom.w3c_touch_events.enabled", 1],
    ["webgl.force-enabled", true],
  ].map(([k, v]) => `user_pref(${JSON.stringify(k)}, ${v});`).join("\n"),
);
children.push(
  new Deno.Command("firefox", {
    args: [
      "--headless",
      "--no-remote",
      "-profile",
      `${tmp}/profile`,
      "--remote-debugging-port",
      String(DEBUG_PORT),
    ],
    stdout: "null",
    stderr: "null",
  }).spawn(),
);

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

async function retry<T>(f: () => Promise<T>, what: string): Promise<T> {
  for (let i = 0; i < 150; i++) {
    try {
      return await f();
    } catch {
      await sleep(100);
    }
  }
  throw new Error(`timed out: ${what}`);
}

await retry(async () => void (await (await fetch(BASE)).body?.cancel()), "krust");

// --- WebDriver BiDi --------------------------------------------------------

const bidi = await retry(
  () =>
    new Promise<WebSocket>((ok, fail) => {
      const ws = new WebSocket(`ws://127.0.0.1:${DEBUG_PORT}/session`);
      ws.onopen = () => ok(ws);
      ws.onerror = fail;
    }),
  "firefox",
);
let nextId = 0;
const pending = new Map<number, (m: any) => void>();
bidi.onmessage = (ev) => {
  const m = JSON.parse(ev.data);
  pending.get(m.id)?.(m);
  pending.delete(m.id);
};
function send(method: string, params: unknown = {}): Promise<any> {
  const id = ++nextId;
  bidi.send(JSON.stringify({ id, method, params }));
  return new Promise((ok, fail) =>
    pending.set(id, (m) => m.type === "error" ? fail(new Error(`${method}: ${m.message}`)) : ok(m.result))
  );
}

await send("session.new", { capabilities: {} });
let context = (await send("browsingContext.create", { type: "tab" })).context;

// Runs before the page's scripts: records what the page sends and copies, and
// wraps the wasm exports to count calls and unfreed results.
function preload() {
  const T: any = {
    sent: [],
    sockets: [],
    clipboard: [],
    opened: [],
    errors: [],
    calls: {},
    boxes: new Set(),
  };
  (window as any).__t = T;
  addEventListener("error", (e) => T.errors.push(String(e.message)));
  addEventListener("unhandledrejection", (e) => T.errors.push(String(e.reason)));
  const RealSocket = WebSocket;
  (window as any).WebSocket = class extends RealSocket {
    constructor(url: string) {
      super(url);
      T.sockets.push(this);
    }
    override send(data: any) {
      T.sent.push(typeof data === "string" ? data : new TextDecoder().decode(data));
      super.send(data);
    }
  };
  Object.defineProperty(navigator, "clipboard", {
    configurable: true,
    value: {
      writeText: (t: string) => (T.clipboard.push(t), Promise.resolve()),
      readText: () => Promise.resolve("from clipboard"),
    },
  });
  (window as any).open = (url: any) => (T.opened.push(String(url)), null);
  const boxed = new Set([
    "init",
    "take_replies",
    "take_title",
    "grid_metrics",
    "version",
    "selected_text",
    "handle_click",
    "mouse_event",
    "take_cwd",
    "take_clipboard",
    "hyperlink_at",
    "pointer_shape",
    "paste_bytes",
    "key_to_bytes",
  ]);
  const real = WebAssembly.instantiateStreaming;
  (WebAssembly as any).instantiateStreaming = async (source: any, imports: any) => {
    const result = await real(source, imports);
    const exports: any = {};
    for (const [name, value] of Object.entries(result.instance.exports)) {
      exports[name] = typeof value !== "function" ? value : (...args: any[]) => {
        T.calls[name] = (T.calls[name] ?? 0) + 1;
        const out = (value as any)(...args);
        if (boxed.has(name) && out) T.boxes.add(out);
        if (name === "free_result") T.boxes.delete(args[0]);
        return out;
      };
    }
    T.exports = exports;
    return { module: result.module, instance: { exports } };
  };
  // Count drawing work: whole frames, rectangles filled, textures made.
  T.draws = T.fills = T.textures = 0;
  const count = (proto: any, name: string, key: string) => {
    const original = proto[name];
    proto[name] = function (this: any, ...args: any[]) {
      if (this.canvas?.id === "terminal-canvas") T[key]++;
      return original.apply(this, args);
    };
  };
  count(WebGL2RenderingContext.prototype, "clear", "draws");
  count(WebGL2RenderingContext.prototype, "createTexture", "textures");
  count(CanvasRenderingContext2D.prototype, "fillRect", "fills");
  // Test-side helpers.
  T.inject = (data: string, text = false) =>
    T.sockets.at(-1).dispatchEvent(
      new MessageEvent("message", { data: text ? data : new TextEncoder().encode(data).buffer }),
    );
  T.json = (name: string) => {
    const x = T.exports;
    const box = x[name]();
    const [ptr, len] = new Uint32Array(x.memory.buffer, box, 2);
    const s = new TextDecoder().decode(new Uint8Array(x.memory.buffer, ptr, len));
    x.free_string(ptr);
    x.free_result(box);
    return JSON.parse(s);
  };
}
await send("script.addPreloadScript", { functionDeclaration: preload.toString() });

async function evaluate<T = any>(expression: string, ctx = context): Promise<T> {
  const r = await send("script.evaluate", {
    expression: `(async () => JSON.stringify(await (${expression})))()`,
    target: { context: ctx },
    awaitPromise: true,
    userActivation: true,
  });
  if (r.type === "exception") throw new Error(r.exceptionDetails.text);
  return r.result.type === "string" ? JSON.parse(r.result.value) : undefined as T;
}
/** Run a function in the page with JSON arguments. */
const page = <T = any>(f: (...a: any[]) => T, ...args: unknown[]) =>
  evaluate<Awaited<T>>(`(${f})(...${JSON.stringify(args)})`);

async function until(f: () => Promise<boolean>, what: string, ms = 3000) {
  const end = Date.now() + ms;
  while (!(await f())) {
    if (Date.now() > end) throw new Error(`never happened: ${what}`);
    await sleep(30);
  }
}

function assert(ok: unknown, what: string) {
  if (!ok) throw new Error(what);
}
function equal(got: unknown, want: unknown, what: string) {
  const [a, b] = [JSON.stringify(got), JSON.stringify(want)];
  if (a !== b) throw new Error(`${what}: got ${a}, want ${b}`);
}

let session = 0;
/** Load the page on a fresh session and wait until it is live. */
async function open(query = "") {
  const id = `check-${++session}`;
  await send("browsingContext.navigate", { context, url: `${BASE}/?s=${id}${query}`, wait: "complete" });
  await until(() => page(() => (window as any).__t?.sent.length > 0), "first message");
  // Past the server's replay.
  await sleep(250);
  return id;
}

const inject = (s: string) => page((s) => (window as any).__t.inject(s), s);
const control = (type: string) =>
  page((type) => (window as any).__t.inject(JSON.stringify({ type }), true), type);
/** Input the page sent, without control messages. */
const sent = () =>
  page(() => (window as any).__t.sent.filter((m: string) => !m.startsWith('{"type":"Resize"')));
const forget = () =>
  page(() => {
    const T = (window as any).__t;
    T.sent.length = T.clipboard.length = T.opened.length = 0;
  });
const clipboard = () => page(() => (window as any).__t.clipboard);
const exported = (name: string) => page((name) => (window as any).__t.exports[name](), name);
const calls = (name: string) => page((name) => (window as any).__t.calls[name] ?? 0, name);

async function frame() {
  await page(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))));
}

/** The client point in the middle of a cell. */
async function at(row: number, col: number) {
  const m = await page(() => (window as any).__t.json("grid_metrics"));
  return { x: Math.round(m.x + (col + 0.5) * m.cw), y: Math.round(m.y + (row + 0.5) * m.ch) };
}

const KEY = { Enter: "\uE007", Shift: "\uE008", Control: "\uE009" };
async function press(...keys: string[]) {
  await send("input.performActions", {
    context,
    actions: [{
      type: "key",
      id: "keyboard",
      actions: [
        ...keys.map((value) => ({ type: "keyDown", value })),
        ...[...keys].reverse().map((value) => ({ type: "keyUp", value })),
      ],
    }],
  });
}
async function mouse(actions: unknown[]) {
  await send("input.performActions", {
    context,
    actions: [{ type: "pointer", id: "mouse", actions }],
  });
}
const move = (p: { x: number; y: number }) => ({ type: "pointerMove", x: p.x, y: p.y });
const down = (button = 0) => ({ type: "pointerDown", button });
const up = (button = 0) => ({ type: "pointerUp", button });
const click = async (p: { x: number; y: number }, button = 0) =>
  await mouse([move(p), down(button), up(button)]);
const drag = async (a: { x: number; y: number }, b: { x: number; y: number }) =>
  await mouse([move(a), down(), move(b), up()]);
async function wheel(p: { x: number; y: number }, deltaY: number) {
  await send("input.performActions", {
    context,
    actions: [{ type: "wheel", id: "wheel", actions: [{ type: "scroll", ...p, deltaX: 0, deltaY }] }],
  });
}

/** Dispatch a synthetic event where keys go; false means the page took it. */
const key = (init: Record<string, unknown>) =>
  page(
    (init) =>
      (document.activeElement ?? document.body).dispatchEvent(
        new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init }),
      ),
    init,
  );

const lines = (n: number) => Array.from({ length: n }, (_, i) => `line${i}\r\n`).join("");

// --- the checks ------------------------------------------------------------

const tests: [string, () => Promise<void>][] = [];
const test = (name: string, f: () => Promise<void>) => tests.push([name, f]);

test("the first message is the size", async () => {
  await open();
  const first = await page(() => JSON.parse((window as any).__t.sent[0]));
  equal(first.type, "Resize", "first message");
  assert(first.cols > 2 && first.rows > 2, "a fitted size");
});

test("every script loads and nothing throws", async () => {
  await open();
  await inject("hello\r\n");
  await frame();
  equal(await page(() => (window as any).__t.errors), [], "errors");
});

test("queries are answered when live", async () => {
  await open();
  await forget();
  await inject("\x1b[5n");
  equal(await sent(), ["\x1b[0n"], "reply");
});

test("replayed output sends no replies, clipboard or bell", async () => {
  await open();
  await forget();
  await control("Reset");
  await inject("\x1b[5n\x07\x1b]52;c;aGk=\x07");
  await control("Live");
  equal(await sent(), [], "replies");
  equal(await clipboard(), [], "clipboard");
  assert(!await page(() => document.querySelector("canvas")!.classList.contains("bell")), "bell");
  await inject("\x1b[5n\x07\x1b]52;c;aGk=\x07");
  equal(await sent(), ["\x1b[0n"], "live reply");
  equal(await clipboard(), ["hi"], "live clipboard");
  assert(await page(() => document.querySelector("canvas")!.classList.contains("bell")), "live bell");
});

test("?clipboard=0 drops an app's copy and says so", async () => {
  await open("&clipboard=0");
  await forget();
  await inject("\x1b]52;c;aGk=\x07");
  equal(await clipboard(), [], "clipboard");
  assert(await page(() => document.getElementById("status")!.textContent!.includes("clipboard=1")), "told");
});

test("a title split across frames is applied", async () => {
  await open();
  await inject("\x1b]2;split ti");
  await inject("tle\x07");
  equal(await page(() => document.title), "split title | terminal", "title");
});

test("output is drawn with render()", async () => {
  await open();
  const before = await calls("render");
  await inject("x");
  await until(async () => await calls("render") > before, "render");
});

test("no results are left unfreed", async () => {
  await open();
  await inject("\x1b[5n\x1b]2;t\x07http://a.example/ text\r\n");
  await press("a");
  await click(await at(3, 3));
  await drag(await at(0, 0), await at(0, 5));
  await inject("\x1b[5n");
  await frame();
  equal(await page(() => (window as any).__t.boxes.size), 0, "boxes");
});

const counter = (name: string) => page((name) => (window as any).__t[name], name);
const zero = () => page(() => { const T = (window as any).__t; T.draws = T.fills = T.textures = 0; });
const screenshot = async () => (await send("browsingContext.captureScreenshot", { context })).data as string;

for (const renderer of ["gl", "2d"]) {
  test(`${renderer}: an unchanged screen is not redrawn`, async () => {
    await open(`&r=${renderer}`);
    await inject("some text\r\n");
    await sleep(300);
    await zero();
    for (let i = 0; i < 3; i++) await exported("render");
    await sleep(1200);
    equal([await counter("draws"), await counter("fills")], [0, 0], "draws, fills");
  });

  test(`${renderer}: drawing only changes matches a full repaint`, async () => {
    await open(`&r=${renderer}`);
    // Page furniture that changes on its own.
    await page(() => document.querySelectorAll("#status, #session-menu, #scrollbar").forEach((e) => e.remove()));
    const steps = [
      "\x1b[2J\x1b[Hplain \x1b[1;31mbold red\x1b[0m \x1b[3;4mitalic under\x1b[0m 中文 🙂\r\n┌──┐\r\n│gy│\r\n└──┘\r\n",
      "typed",
      "\x1b[1;1H\x1b[K",
      "\x1b[3;2H\x1b[41m  \x1b[0m\x1b[2;30H▓▓",
      "\x1b]4;1;#00ff00\x07",
      "\x1b[60;1H" + "scrolling line\r\n".repeat(3),
      "\x1b[?25l",
      "\x1b[?25h\x1b[4 q",
      "\x1b[2J",
      "\x1b]104\x07after",
    ];
    for (const [i, step] of steps.entries()) {
      await inject(step);
      await frame();
      const partial = await screenshot();
      await exported("repaint");
      await frame();
      assert(partial === await screenshot(), `step ${i} left something stale`);
    }
  });
}

test("2d: typing redraws only the row it changed", async () => {
  await open("&r=2d");
  await inject("\x1b[41mred\x1b[0m\r\n".repeat(30));
  await sleep(300);
  await zero();
  await inject("x");
  await frame();
  const fills = await counter("fills");
  assert(fills > 0 && fills < 10, `fills: ${fills}`);
});

// A canvas or glyph texture can come back from a long pause as garbage with
// the context never reported lost, so nothing from before is trusted.
test("returning to the tab rebuilds the renderer and redraws", async () => {
  await open("&r=gl");
  await sleep(300);
  await zero();
  const before = await calls("rebuild_webgl");
  await page(() => dispatchEvent(new Event("focus")));
  await sleep(400);
  assert(await calls("rebuild_webgl") > before, "not rebuilt");
  assert(await counter("textures") > 0, "glyphs not baked again");
  assert(await counter("draws") >= 3, "no follow-up redraws");
});

test("a resize keeps the glyph atlas while cells keep their size", async () => {
  await open("&r=gl");
  await sleep(300);
  await zero();
  await send("browsingContext.setViewport", { context, viewport: { width: 700, height: 500 } });
  try {
    await sleep(500);
    equal(await counter("textures"), 0, "textures");
    assert(await counter("draws") > 0, "nothing was redrawn");
  } finally {
    await send("browsingContext.setViewport", { context, viewport: null });
  }
});

test("an exited shell is not restarted until Enter", async () => {
  await open();
  await forget();
  await press(..."exit", KEY.Enter);
  await until(() => page(() => (window as any).__t.sockets.at(-1).readyState === 3), "close");
  await sleep(2500);
  equal(await page(() => (window as any).__t.sockets.length), 1, "sockets");
  await forget();
  await press("x");
  equal(await page(() => (window as any).__t.sockets.length), 1, "other keys");
  await press(KEY.Enter);
  await until(() => page(() => (window as any).__t.sockets.at(-1).readyState === 1), "new shell");
  equal(await page(() => (window as any).__t.sockets.length), 2, "sockets");
  await until(() => page(() => (window as any).__t.sent.length > 0), "size");
  equal(await page(() => JSON.parse((window as any).__t.sent[0]).type), "Resize", "first message");
});

test("a dropped connection reconnects", async () => {
  await open();
  await page(() => (window as any).__t.sockets[0].close());
  await until(() => page(() => (window as any).__t.sockets[1]?.readyState === 1), "reconnect", 5000);
});

test("Ctrl+Shift+C copies and Ctrl+C without a selection interrupts", async () => {
  await open();
  await inject("copy me\r\n");
  await drag(await at(0, 0), await at(0, 6));
  await forget();
  await press(KEY.Control, KEY.Shift, "C");
  equal(await clipboard(), ["copy me"], "clipboard");
  assert(!await key({ key: "C", ctrlKey: true, shiftKey: true }), "kept from the browser");
  equal(await sent(), [], "nothing typed");
  await click(await at(3, 3));
  await forget();
  await press(KEY.Control, "c");
  equal(await sent(), ["\x03"], "interrupt");
});

test("zoom, Cmd and paste shortcuts stay with the browser", async () => {
  await open();
  await forget();
  for (const k of ["+", "-", "=", "0"]) assert(await key({ key: k, ctrlKey: true }), `ctrl+${k}`);
  for (const k of ["r", "v", "t"]) assert(await key({ key: k, metaKey: true }), `meta+${k}`);
  assert(await key({ key: "V", ctrlKey: true, shiftKey: true }), "ctrl+shift+v");
  assert(await key({ key: "v", ctrlKey: true }), "ctrl+v");
  assert(await key({ key: "Insert", shiftKey: true }), "shift+insert");
  equal(await sent(), [], "nothing typed");
});

test("AltGr characters are typed as they are", async () => {
  await open();
  await forget();
  await key({ key: "@", ctrlKey: true, altKey: true, modifierAltGraph: true });
  await key({ key: "c", ctrlKey: true, altKey: true, modifierAltGraph: true });
  equal(await sent(), ["@", "c"], "typed");
});

test("modified keys reach the app", async () => {
  await open();
  await forget();
  for (
    const init of [
      { key: "PageUp" },
      { key: "PageDown", shiftKey: true },
      { key: "Enter", shiftKey: true },
      { key: "Enter", ctrlKey: true },
    ]
  ) await key(init);
  equal(await sent(), ["\x1b[5~", "\x1b[6;2~", "\x1b\r", "\x1b[13;5u"], "bytes");
});

test("Ctrl+wheel is not swallowed", async () => {
  await open();
  await inject("\x1b[?1000h\x1b[?1006h");
  await forget();
  const taken = await page(() =>
    !document.querySelector("canvas")!.dispatchEvent(
      new WheelEvent("wheel", { bubbles: true, cancelable: true, ctrlKey: true, deltaY: -100 }),
    )
  );
  assert(!taken, "default prevented");
  equal(await sent(), [], "reports");
  await wheel(await at(2, 2), -100);
  equal(await sent(), ["\x1b[<64;3;3M"], "plain wheel");
});

test("the wheel scrolls history, or sends arrows in a full-screen app", async () => {
  await open();
  await inject(lines(100));
  await wheel(await at(2, 2), -100);
  equal(await exported("scroll_offset"), 3, "offset");
  await inject("\x1b[?1049h");
  await forget();
  await wheel(await at(2, 2), -100);
  equal(await sent(), ["\x1b[A"], "arrows");
});

test("IME text and mobile keyboards go through the textarea", async () => {
  await open();
  equal(await page(() => document.activeElement?.tagName), "TEXTAREA", "focused");
  await click(await at(2, 2));
  equal(await page(() => document.activeElement?.tagName), "TEXTAREA", "focused after a click");
  await forget();
  assert(await key({ key: "Dead" }), "dead key left alone");
  assert(await key({ key: "a", isComposing: true }), "composing key left alone");
  assert(await key({ key: "Process", keyCode: 229 }), "IME key left alone");
  equal(await sent(), [], "nothing yet");
  await page(() => {
    const t = document.activeElement as HTMLTextAreaElement;
    const fire = (e: Event) => t.dispatchEvent(e);
    fire(new CompositionEvent("compositionstart"));
    t.value = "にほ";
    fire(new InputEvent("input", { isComposing: true, inputType: "insertCompositionText" }));
    t.value = "日本";
    fire(new CompositionEvent("compositionend", { data: "日本" }));
    fire(new InputEvent("input", { inputType: "insertCompositionText" }));
    t.value = "é";
    fire(new InputEvent("input", { inputType: "insertText", data: "é" }));
    fire(new InputEvent("beforeinput", { cancelable: true, inputType: "deleteContentBackward" }));
    fire(new InputEvent("beforeinput", { cancelable: true, inputType: "insertLineBreak" }));
  });
  equal(await sent(), ["日本", "é", "\x7f", "\r"], "typed");
  equal(await page(() => (document.activeElement as HTMLTextAreaElement).value), "", "emptied");
});

test("real typing is sent once", async () => {
  await open();
  await forget();
  await press("h");
  await press(" ");
  await press(KEY.Shift, "I");
  equal(await sent(), ["h", " ", "I"], "typed");
});

for (
  const [how, input] of [
    ["typing", () => press("a")],
    ["pasting", () =>
      page(() => {
        const clipboardData = new DataTransfer();
        clipboardData.setData("text", "pasted");
        // Firefox ignores `clipboardData` here and takes `data`.
        const init = { bubbles: true, cancelable: true, clipboardData, data: "pasted", dataType: "text/plain" };
        document.activeElement!.dispatchEvent(new ClipboardEvent("paste", init));
      })],
  ] as const
) {
  test(`${how} returns to the bottom and clears the selection`, async () => {
    await open();
    await inject(lines(100));
    await drag(await at(0, 0), await at(0, 3));
    await wheel(await at(2, 2), -200);
    await forget();
    await input();
    equal(await sent(), [how === "typing" ? "a" : "pasted"], "sent");
    equal(await exported("scroll_offset"), 0, "offset");
    await forget();
    await press(KEY.Control, "c");
    equal(await clipboard(), [], "selection gone");
  });
}

test("a new drag does not extend the last one", async () => {
  await open();
  await inject("first\r\n");
  await drag(await at(0, 0), await at(0, 4));
  await inject(lines(200));
  await forget();
  await drag(await at(0, 0), await at(0, 4));
  const [text] = await clipboard();
  assert(/^line\d/.test(text) && !text.includes("\n"), `copied ${JSON.stringify(text)}`);
});

test("middle click pastes, or says why it cannot", async () => {
  await open();
  await forget();
  await click(await at(2, 2), 1);
  await until(async () => (await sent()).includes("from clipboard"), "paste");
  await page(() => Object.defineProperty(navigator, "clipboard", { configurable: true, value: undefined }));
  await forget();
  await click(await at(2, 2), 1);
  await until(
    () => page(() => document.getElementById("status")!.textContent!.includes("Ctrl+Shift+V")),
    "explanation",
  );
  await drag(await at(0, 0), await at(0, 3));
  equal(await page(() => (window as any).__t.errors), [], "errors");
});

/** Send a touch event at a client point. */
const touch = (type: string, p: { x: number; y: number }) =>
  page(
    (type, p) => {
      const target = document.querySelector("canvas")!;
      const t = new Touch({ identifier: 1, target, clientX: p.x, clientY: p.y });
      const none = type === "touchend" || type === "touchcancel";
      return target.dispatchEvent(
        new TouchEvent(type, {
          bubbles: true,
          cancelable: true,
          touches: none ? [] : [t],
          changedTouches: [t],
        }),
      );
    },
    type,
    p,
  );

test("a swipe scrolls and does not select", async () => {
  await open();
  await inject(lines(100));
  await forget();
  const a = await at(5, 5), b = await at(11, 5);
  await touch("touchstart", a);
  await touch("touchmove", b);
  equal(await exported("scroll_offset"), 6, "offset");
  await sleep(600);
  await touch("touchmove", a);
  await touch("touchend", a);
  equal(await exported("scroll_offset"), 0, "back down");
  equal(await clipboard(), [], "clipboard");
});

test("a fast swipe keeps scrolling after the finger lifts, then stops", async () => {
  await open();
  await inject(lines(300));
  await forget();
  const a = await at(15, 5);
  // The whole swipe in one call, so WebDriver latency cannot slow it.
  const lifted = await page(async (y0: number, x: number) => {
    const target = document.querySelector("canvas")!;
    const fire = (type: string, y: number) => {
      const t = new Touch({ identifier: 1, target, clientX: x, clientY: y });
      const none = type === "touchend";
      target.dispatchEvent(new TouchEvent(type, {
        bubbles: true, cancelable: true, touches: none ? [] : [t], changedTouches: [t],
      }));
    };
    fire("touchstart", y0);
    for (let i = 1; i <= 6; i++) {
      await new Promise((r) => setTimeout(r, 12));
      fire("touchmove", y0 + i * 30);
    }
    fire("touchend", y0 + 180);
    return (window as any).__t.exports.scroll_offset();
  }, a.y, a.x);
  await sleep(300);
  const during = await exported("scroll_offset");
  if (!(during > lifted)) throw new Error(`no fling: ${lifted} -> ${during}`);
  await sleep(6000);
  const settled = await exported("scroll_offset");
  await sleep(300);
  equal(await exported("scroll_offset"), settled, "stopped");
});

test("a touch stops a fling at once", async () => {
  await open();
  await inject(lines(300));
  await forget();
  const a = await at(15, 5);
  await page(async (y0: number, x: number) => {
    const target = document.querySelector("canvas")!;
    const fire = (type: string, y: number) => {
      const t = new Touch({ identifier: 1, target, clientX: x, clientY: y });
      const none = type === "touchend";
      target.dispatchEvent(new TouchEvent(type, {
        bubbles: true, cancelable: true, touches: none ? [] : [t], changedTouches: [t],
      }));
    };
    fire("touchstart", y0);
    for (let i = 1; i <= 6; i++) {
      await new Promise((r) => setTimeout(r, 12));
      fire("touchmove", y0 + i * 30);
    }
    fire("touchend", y0 + 180);
  }, a.y, a.x);
  await sleep(150);
  await touch("touchstart", a);
  const stopped = await exported("scroll_offset");
  await sleep(500);
  equal(await exported("scroll_offset"), stopped, "kept scrolling after the touch");
  await touch("touchend", a);
});

test("a swipe in a mouse app reports the wheel", async () => {
  await open();
  await inject("\x1b[?1000h\x1b[?1006h");
  await forget();
  await touch("touchstart", await at(5, 5));
  await touch("touchmove", await at(8, 5));
  await touch("touchend", await at(8, 5));
  equal(await sent(), ["\x1b[<64;6;9M"], "reports");
});

test("a long press selects, and touchcancel abandons it", async () => {
  await open();
  await inject("touch text\r\n");
  await forget();
  await touch("touchstart", await at(0, 0));
  await touch("touchcancel", await at(0, 0));
  await sleep(600);
  await touch("touchmove", await at(0, 4));
  await touch("touchend", await at(0, 4));
  equal(await clipboard(), [], "cancelled");
  await touch("touchstart", await at(0, 0));
  await sleep(600);
  await touch("touchmove", await at(0, 4));
  await touch("touchend", await at(0, 4));
  equal(await clipboard(), ["touch"], "selected");
});

test("the sync stall timer restarts with each frame", async () => {
  await open();
  await inject("\x1b[?2026hone");
  await sleep(200);
  await inject("\x1b[?2026l\x1b[?2026htwo");
  await sleep(200);
  equal(await calls("flush_sync"), 0, "flushed the second frame early");
  await until(async () => await calls("flush_sync") === 1, "stall flush");
});

const cursor = () => page(() => document.querySelector("canvas")!.style.cursor);

test("pointer shapes, and Shift is forgotten on blur", async () => {
  await open();
  await inject("word http://a.example/ \r\n");
  await mouse([move(await at(0, 1))]);
  equal(await cursor(), "text", "over text");
  await mouse([move(await at(0, 8))]);
  equal(await cursor(), "pointer", "over a link");
  await mouse([move(await at(3, 1))]);
  equal(await cursor(), "", "over blank");
  await inject("\x1b]22;crosshair\x07");
  await frame();
  equal(await cursor(), "crosshair", "asked for by the app");
  await inject("\x1b]22;default\x07\x1b[?1000h");
  await mouse([move(await at(0, 1))]);
  equal(await cursor(), "", "mouse app");
  await page(() => window.dispatchEvent(new KeyboardEvent("keydown", { key: "Shift" })));
  equal(await cursor(), "text", "with Shift");
  await page(() => window.dispatchEvent(new Event("blur")));
  equal(await cursor(), "", "after blur");
});

test("a click opens a link and a mouse app does not see it", async () => {
  await open();
  await inject("go http://a.example/x now\r\n");
  await forget();
  await click(await at(0, 6));
  equal(await page(() => (window as any).__t.opened), ["http://a.example/x"], "opened");
  await inject("\x1b[?1000h\x1b[?1006h");
  await forget();
  await click(await at(0, 6));
  equal(await page(() => (window as any).__t.opened), ["http://a.example/x"], "opened");
  equal(await sent(), [], "not reported");
  await forget();
  await drag(await at(0, 6), await at(2, 6));
  equal(await page(() => (window as any).__t.opened), [], "drag opens nothing");
  equal(await sent(), ["\x1b[<0;7;1M", "\x1b[<0;7;3m"], "drag is reported");
});

test("focus reports and the right-click menu follow the app", async () => {
  await open();
  await inject("\x1b[?1004h");
  await forget();
  await page(() => {
    window.dispatchEvent(new Event("blur"));
    window.dispatchEvent(new Event("focus"));
  });
  equal(await sent(), ["\x1b[O", "\x1b[I"], "reports");
});

const DPR = (devicePixelRatio: number | null) =>
  send("browsingContext.setViewport", { context, devicePixelRatio });

test("a new device pixel ratio refits the canvas", async () => {
  await open();
  await DPR(2);
  try {
    await until(
      () => page(() => document.querySelector("canvas")!.width === Math.round(innerWidth * 2)),
      "refit",
    );
  } finally {
    await DPR(null);
  }
});

test("a frame with no size does not shrink the shell", async () => {
  await open();
  const resizes = () => page(() => (window as any).__t.sent.filter((m: string) => m.includes('"Resize"')));
  await sleep(300);
  const before = await resizes();
  await page(() => {
    Object.defineProperty(window, "innerWidth", { configurable: true, value: 0 });
    dispatchEvent(new Event("resize"));
  });
  await sleep(300);
  const after = await resizes();
  equal(after.slice(before.length).filter((m: string) => !m.includes(before.at(-1)!)), [], "resizes");
});

test("the session menu holds its order while open", async () => {
  const other = await open();
  const mine = await open();
  const ids = () => page(() => [...document.querySelectorAll<HTMLAnchorElement>("#session-panel > a")].map((a) => new URL(a.href).searchParams.get("s")));
  const button = await page(() => {
    const r = document.querySelector("#session-menu button")!.getBoundingClientRect();
    return { x: Math.round(r.x + r.width / 2), y: Math.round(r.y + r.height / 2) };
  });
  await click(button);
  await until(async () => (await ids()).includes(mine), "rows");
  const before = await ids();
  const current = () => new URL(document.querySelector<HTMLAnchorElement>("#session-panel a.current")!.href).searchParams.get("s");
  equal(await page(current), mine, "current");
  const row = () => [...document.querySelector("#session-panel a.current")!.children].map((e) => e.className);
  equal(await page(row), ["title", "age"], "a row shows its name and age only");
  const ws = new WebSocket(`ws://127.0.0.1:${PORT}/ws?s=${other}`);
  await new Promise((r) => ws.onopen = r);
  ws.send(JSON.stringify({ type: "Input", data: "say hello\r" }));
  await sleep(2600);
  ws.close();
  equal(await ids(), before, "order");
  await forget();
  await press("z");
  equal(await sent(), [], "keys stay out of the terminal");
  await press("\uE00C"); // Escape
  assert(await page(() => document.getElementById("session-panel")!.hidden), "closed");
  await press("z");
  equal(await sent(), ["z"], "typing again");
});

test("the menu switches lan access without losing the terminal", async () => {
  const id = await open();
  const centre = (selector: string) =>
    page((selector) => {
      const r = document.querySelector(selector)!.getBoundingClientRect();
      return { x: Math.round(r.x + r.width / 2), y: Math.round(r.y + r.height / 2) };
    }, selector);
  const label = () => page(() => document.querySelector("#session-panel button.lan")?.textContent ?? "");
  const saved = async () => JSON.parse(await Deno.readTextFile(`${tmp}/config/bitshift/krust/config.json`)).host;
  await click(await centre("#session-menu button"));
  for (const [before, after, host] of [["off", "on", "0.0.0.0"], ["on", "off", "127.0.0.1"]]) {
    await until(async () => await label() === `LAN access: ${before}`, before);
    await click(await centre("#session-panel button.lan"));
    await until(async () => await label() === `LAN access: ${after}`, after);
    equal(await saved(), host, "saved host");
    // The listener was replaced; new connections and the old one both work.
    await until(async () => (await fetch(`${BASE}/sessions`).then((r) => r.json())).some((s: any) => s.id === id), "listening");
  }
  await press("\uE00C"); // Escape
  await forget();
  await press("z");
  equal(await sent(), ["z"], "typing");
  equal(await calls("reset_terminal"), 1, "the terminal did not reconnect");
});

const menuButton = async (name: string) => {
  const at = () =>
    page((name) => {
      const b = document.querySelector(`#session-panel footer .${name}`);
      if (!b) return null;
      const r = b.getBoundingClientRect();
      return { x: Math.round(r.x + r.width / 2), y: Math.round(r.y + r.height / 2) };
    }, name);
  if (!await at()) {
    await click(await page(() => {
      const r = document.querySelector("#session-menu button")!.getBoundingClientRect();
      return { x: Math.round(r.x + r.width / 2), y: Math.round(r.y + r.height / 2) };
    }));
    await until(async () => !!await at(), name);
  }
  return await at() as { x: number; y: number };
};
const tabs = async () => (await send("browsingContext.getTree", {})).contexts as { context: string; url: string }[];
const terminals = async () => (await fetch(`${BASE}/sessions`).then((r) => r.json())).map((s: any) => s.id) as string[];

test("new tab opens another terminal, and close tab ends it", async () => {
  const mine = await open();
  const before = (await tabs()).map((t) => t.context);
  await click(await menuButton("new"));
  let opened: { context: string; url: string } | undefined;
  await until(async () => {
    opened = (await tabs()).find((t) => !before.includes(t.context) && t.url.includes("?s="));
    return !!opened;
  }, "new tab");
  const other = new URL(opened!.url).searchParams.get("s")!;
  assert(other !== mine, "same terminal");
  await until(async () => (await terminals()).includes(other), "shell");

  // Close it from its own menu.
  const main = context;
  context = opened!.context;
  try {
    await send("browsingContext.activate", { context });
    await until(() => evaluate("!!window.__t && window.__t.sent.length > 0", context), "page");
    await click(await menuButton("close"));
    await sleep(300);
    assert((await terminals()).includes(other), "one click closed it");
    await click(await menuButton("close"));
    await until(async () => !(await tabs()).some((t) => t.context === opened!.context), "tab closed");
  } finally {
    context = main;
    await send("browsingContext.activate", { context });
  }
  const left = await terminals();
  assert(!left.includes(other) && left.includes(mine), "wrong shell ended");
});

test("close tab moves to another terminal when the browser keeps the tab", async () => {
  await open();
  const mine = await open();
  // As for a tab the user opened: scripts may not close it.
  await page(() => window.close = () => {});
  await click(await menuButton("close"));
  await click(await menuButton("close"));
  await until(async () => !(await page(() => location.href)).includes(mine), "moved");
  assert(!(await terminals()).includes(mine), "shell still running");
});

test("no session menu when embedded", async () => {
  const src = encodeURIComponent(`${BASE}/?s=framed`);
  await send("browsingContext.navigate", { context, url: `${PARENT}/?src=${src}`, wait: "complete" });
  const frameContext = async () => {
    const tree = await send("browsingContext.getTree", { root: context });
    return tree.contexts[0].children[0]?.context;
  };
  await until(async () => !!await frameContext(), "frame");
  const child = await frameContext();
  await until(() => evaluate("!!window.__t && window.__t.sent.length > 0", child), "framed page");
  assert(await evaluate("!document.getElementById('session-menu')", child), "menu");
});

// Both renderers: glyphs land in their cells, rules have no seams, and the two
// agree on where text sits.
const extents: Record<string, number[]> = {};
for (const renderer of ["2d", "gl"]) {
  test(`${renderer} renderer draws`, async () => {
    await open(`&r=${renderer}`);
    await inject(`\x1b[?25lTgx_中\r\n${"─".repeat(20)}\r\n${"█\r\n".repeat(3)}`);
    await sleep(300);
    const shot = (await send("browsingContext.captureScreenshot", { context })).data;
    const found = await page(async (png) => {
      const image = await createImageBitmap(await (await fetch("data:image/png;base64," + png)).blob());
      const c = new OffscreenCanvas(image.width, image.height).getContext("2d")!;
      c.drawImage(image, 0, 0);
      const m = (window as any).__t.json("grid_metrics");
      const dpr = image.width / innerWidth;
      const cell = (row: number, col: number, span = 1) => {
        const [w, h] = [Math.round(m.cw * dpr * span), Math.round(m.ch * dpr)];
        const data = c.getImageData(
          Math.round((m.x + col * m.cw) * dpr),
          Math.round((m.y + row * m.ch) * dpr),
          w,
          h,
        ).data;
        const lit = (x: number, y: number) => data[4 * (y * w + x)] > 100;
        const rows = [...Array(h).keys()].filter((y) => [...Array(w).keys()].some((x) => lit(x, y)));
        const full = [...Array(w).keys()].filter((x) => [...Array(h).keys()].some((y) => lit(x, y)));
        return { top: rows[0] ?? -1, bottom: rows.at(-1) ?? -1, columns: full.length, rows: rows.length, w, h };
      };
      return {
        renderer: (window as any).__t.calls.init,
        glyphs: [cell(0, 0), cell(0, 1), cell(0, 2), cell(0, 3), cell(0, 4, 2)],
        rule: cell(1, 0, 20),
        blocks: [cell(2, 0), cell(3, 0), cell(4, 0)],
        status: document.getElementById("status")!.textContent,
      };
    }, shot);
    assert(found.status!.includes(renderer === "gl" ? "(GL)" : "(2D)"), `status ${found.status}`);
    assert(found.glyphs.every((g) => g.top >= 0), "a glyph is missing");
    equal(found.rule.columns, found.rule.w, "seams in ─");
    for (const b of found.blocks) equal(b.rows, b.h, "seams in █");
    extents[renderer] = found.glyphs.flatMap((g) => [g.top, g.bottom]);
  });
}
test("the renderers agree on glyph height", async () => {
  assert(extents["2d"] && extents.gl, "needs both renderer checks");
  extents["2d"].forEach((v, i) => assert(Math.abs(v - extents.gl[i]) <= 2, `${extents["2d"]} / ${extents.gl}`));
});

// --- run -------------------------------------------------------------------

let failed = 0, ran = 0;
try {
  for (const [name, f] of tests) {
    if (!name.includes(FILTER)) continue;
    ran++;
    try {
      await f();
      console.log(`ok    ${name}`);
    } catch (e) {
      failed++;
      console.log(`FAIL  ${name}\n      ${(e as Error).message}`);
    }
    await send("input.releaseActions", { context });
  }
} finally {
  bidi.close();
  await parent.shutdown();
  for (const child of children) {
    child.kill("SIGTERM");
    await child.status;
  }
  await Deno.remove(tmp, { recursive: true }).catch(() => {});
}
console.log(`${ran - failed}/${ran} passed`);
Deno.exit(failed ? 1 : 0);
