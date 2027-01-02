// gptype background service worker: owns the WebSocket to the Rust bridge
// (127.0.0.1 only, per-install token), forwards insert requests to the
// content script of the active tab, and maps the toggle command.
import type { ClientMsg, ServerMsg } from "./shared/protocol";

const V = 1;
const DEFAULT_PORT = 47321;

let ws: WebSocket | null = null;
let recording = false;
let reconnectTimer: number | undefined;
let connecting = false;
let heartbeat: number | undefined;

// MV3 service workers are killed after ~30s without events. Traffic on an
// open WebSocket counts as activity (Chrome 116+), so we ping the bridge
// every 20s; an alarm also wakes the worker and reconnects if it died.
const HEARTBEAT_MS = 20_000;
const KEEPALIVE_ALARM = "gptype-keepalive";

// The frame that last reported a focused editor, so inserts go to that
// frame instead of whichever frame happens to answer first.
let editorFrame: { tabId: number; frameId: number } | null = null;
const EDITABLE = new Set(["input", "textarea", "contenteditable"]);

async function bridgeSettings(): Promise<{ port: number; token: string }> {
  const stored = await chrome.storage.local.get(["bridgePort", "bridgeToken"]);
  return {
    port: typeof stored.bridgePort === "number" ? stored.bridgePort : DEFAULT_PORT,
    token: typeof stored.bridgeToken === "string" ? stored.bridgeToken : "",
  };
}

function send(msg: ClientMsg): void {
  if (ws && ws.readyState === WebSocket.OPEN) {
    ws.send(JSON.stringify(msg));
  }
}

async function handleInsert(reqId: string, text: string): Promise<void> {
  const reply = (ok: boolean, reason?: string) =>
    send({ type: "insert_result", v: V, request_id: reqId, ok, reason: reason ?? null });
  try {
    const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
    if (!tab?.id) return reply(false, "no-active-tab");
    if (!(await chrome.windows.getLastFocused()).focused) return reply(false, "browser-not-focused");
    const payload = { gptype: "insert_request", request_id: reqId, text };
    const frameId = editorFrame && editorFrame.tabId === tab.id ? editorFrame.frameId : undefined;
    let response: { ok?: boolean; reason?: string } | undefined;
    try {
      response = frameId !== undefined
        ? await chrome.tabs.sendMessage(tab.id, payload, { frameId })
        : await chrome.tabs.sendMessage(tab.id, payload);
    } catch {
      if (frameId === undefined) return reply(false, "no-content-script");
      // The remembered frame is gone (navigated/removed): try every frame.
      editorFrame = null;
      try {
        response = await chrome.tabs.sendMessage(tab.id, payload);
      } catch {
        return reply(false, "no-content-script");
      }
    }
    if (response?.ok) reply(true);
    else reply(false, response?.reason ?? "unsupported-editor");
  } catch {
    reply(false, "insert-error");
  }
}

function onBridgeMessage(raw: string): void {
  let msg: ServerMsg;
  try {
    msg = JSON.parse(raw) as ServerMsg;
  } catch {
    return;
  }
  switch (msg.type) {
    case "session_state":
      recording = msg.state === "recording";
      chrome.action.setBadgeText({ text: recording ? "●" : "" }).catch(() => undefined);
      chrome.action.setTitle({
        title: recording ? "gptype — recording (click to stop)" : "gptype — click to dictate",
      }).catch(() => undefined);
      break;
    case "insert_request":
      void handleInsert(msg.request_id, msg.text);
      break;
    default:
      // transcript_partial / transcript_final / session_error: handled by the
      // desktop UI; the extension only needs state + insert routing.
      break;
  }
}

async function connect(): Promise<void> {
  if (connecting || (ws && ws.readyState <= WebSocket.OPEN)) return;
  connecting = true;
  try {
    const { port, token } = await bridgeSettings();
    if (!token) return; // not configured yet; the options page triggers a reconnect
    const url = `ws://127.0.0.1:${port}/ws?token=${encodeURIComponent(token)}`;
    try {
      ws = new WebSocket(url);
    } catch {
      scheduleReconnect();
      return;
    }
  } finally {
    connecting = false;
  }
  ws.onopen = () => {
    const version = chrome.runtime.getManifest().version ?? "0.1.0";
    send({ type: "hello", v: V, ext_version: version });
    self.clearInterval(heartbeat);
    heartbeat = self.setInterval(() => send({ type: "ping", v: V }), HEARTBEAT_MS);
  };
  ws.onmessage = (ev) => onBridgeMessage(String(ev.data));
  ws.onclose = () => {
    ws = null;
    self.clearInterval(heartbeat);
    heartbeat = undefined;
    scheduleReconnect();
  };
  ws.onerror = () => {
    try { ws?.close(); } catch { /* already closing */ }
  };
}

function scheduleReconnect(): void {
  if (reconnectTimer !== undefined) return;
  reconnectTimer = setTimeout(() => {
    reconnectTimer = undefined;
    void connect();
  }, 2000) as unknown as number;
}

function toggle(): void {
  send(recording ? { type: "session_stop", v: V } : { type: "session_start", v: V });
}

chrome.commands.onCommand.addListener((command) => {
  if (command === "toggle-dictation") toggle();
});

chrome.action.onClicked.addListener(() => toggle());

chrome.runtime.onMessage.addListener((message, sender) => {
  if (message && message.gptype === "editor_focused" && typeof message.kind === "string") {
    const tabId = sender.tab?.id;
    if (tabId !== undefined) {
      const frameId = sender.frameId ?? 0;
      if (EDITABLE.has(message.kind)) {
        editorFrame = { tabId, frameId };
      } else if (editorFrame && editorFrame.tabId === tabId && editorFrame.frameId === frameId) {
        editorFrame = null;
      }
    }
    send({ type: "editor_focused", v: V, kind: message.kind });
  }
});

chrome.alarms.create(KEEPALIVE_ALARM, { periodInMinutes: 0.5 });
chrome.alarms.onAlarm.addListener((alarm) => {
  if (alarm.name === KEEPALIVE_ALARM && (!ws || ws.readyState > WebSocket.OPEN)) void connect();
});

chrome.storage.onChanged.addListener((changes, area) => {
  if (area === "local" && (changes.bridgePort || changes.bridgeToken)) {
    try { ws?.close(); } catch { /* socket replaced below */ }
    ws = null;
    void connect();
  }
});

void connect();
