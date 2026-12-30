// Options page: bridge port + token, persisted to chrome.storage.local.
// The token is the ONLY credential the extension ever holds.

const portEl = document.getElementById("port") as HTMLInputElement;
const tokenEl = document.getElementById("token") as HTMLInputElement;
const statusEl = document.getElementById("status") as HTMLElement;
const saveBtn = document.getElementById("save") as HTMLButtonElement;

async function load(): Promise<void> {
  const stored = await chrome.storage.local.get(["bridgePort", "bridgeToken"]);
  if (typeof stored.bridgePort === "number") portEl.value = String(stored.bridgePort);
  if (typeof stored.bridgeToken === "string") tokenEl.value = stored.bridgeToken;
}

saveBtn.addEventListener("click", async () => {
  const port = Number.parseInt(portEl.value, 10);
  if (!Number.isInteger(port) || port < 1 || port > 65535) {
    statusEl.textContent = "Port must be between 1 and 65535.";
    return;
  }
  await chrome.storage.local.set({
    bridgePort: port,
    bridgeToken: tokenEl.value.trim(),
  });
  statusEl.textContent = "Saved. The background worker reconnects automatically.";
});

void load();
