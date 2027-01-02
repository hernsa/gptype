# gptype

Pure-Rust bridge that puts GPT talk-to-text **anywhere on Windows** — desktop
apps and web pages alike. Press a hotkey, speak, and the transcript lands in
the focused field. No Electron, no Tauri, no WebView. gptype is **not** a new
speech-to-text engine: it records audio, sends it to a transcription provider,
and inserts the result where your cursor already is.

## Quick start

1. Build (Rust stable + MSVC or MinGW-w64; Windows 10/11):

   ```powershell
   cargo build --release -p gptype-desktop
   ```

2. Run `target\release\gptype.exe`. A tray icon appears. First run creates
   `%APPDATA%\gptype\config.toml` with defaults.
3. Default provider is `chatgpt-bridge`: just press the hotkey — no account,
   no API key needed. (Other providers are in the tray menu, see below.)
4. Press `Ctrl+Alt+D`, speak, press it again. While it says "Transcribing",
   pressing the hotkey again **cancels** instead of queueing a new recording.
   If something goes wrong the pill shows a short message; details are in
   `%APPDATA%\gptype\gptype.log` (tray menu → **Open log**).

## Hotkeys

| Action | Default | Notes |
|---|---|---|
| Toggle dictation | `Ctrl+Alt+D` | Start, speak, press again to transcribe + insert |
| Push-to-talk (optional) | `hotkey_mode = "push-to-talk"`, then `ptt_key` (e.g. `F8`, `CapsLock`) or `ptt_chord` (default `Ctrl+Alt+M`) | Hold to record, release to insert. The trigger key is swallowed while held. Bare letters/digits/Space are rejected so typing never breaks |
| Extension toggle | `Ctrl+Shift+G` | Browser-only start/stop, from the MV3 extension |

Change hotkeys in `config.toml` (`hotkey`, `hotkey_mode`, `ptt_key`,
`ptt_chord`). Chords are `Ctrl/Alt/Shift/Win` + a letter, digit, or `F1`–`F12`.
If a hotkey cannot be registered (for example another app owns it), the pill
shows "Hotkey unavailable" / "Push-to-talk unavailable" and the reason is in
the log. Recording stops automatically at 10 minutes and the audio recorded
so far is transcribed.

## Providers

Select via tray menu or `config.toml` (`provider`):

- **`mock`** — offline test provider; returns a canned transcript (smoke tests
  only — not the default).
- **`openai-file`** — official OpenAI file transcription (`gpt-transcribe`,
  ~$0.0045/audio-min). Needs an official OpenAI API key: set
  `OPENAI_API_KEY` in the environment or store it with key `openai-api-key`
  in Windows Credential Manager. Base URL/model are configurable
  (`openai.base_url`, `openai.model`).
- **`openai-live`** — OpenAI Realtime streaming transcription
  (`gpt-live-transcribe`, ~$0.017/min). Same key requirements.
- **`chatgpt-bridge`** (default) — ChatGPT's own dictation endpoint
  (`POST chatgpt.com/backend-api/transcribe`), **anonymous first:** the same
  unauthenticated dictation the web app offers in incognito mode — no account,
  no API key, no billing. (Anonymous quota is small and rate-limited.) If the
  anonymous path is rejected (401/402/403), it falls back to a signed-in
  ChatGPT/Codex session (`~/.codex/auth.json`, JWT refreshed via the installed
  `codex.exe` app-server). **Unofficial and fragile:** the endpoint can change
  with app updates and private-endpoint use carries account risk. Protocol
  observed in the reference implementation below; see `docs/spike-m0.md` for
  the official-app verification checklist.

  Credit: GPT Voice Windows by gitgoap —
  <https://github.com/gitgoap/gpt-voice-windows> (attribution license;
  independent port of entropyconquers/gpt-voice. Adapted protocol code in
  `gptype` carries this credit per that license.)

Third-party OpenAI-compatible gateways are not assumed to support audio:
provider profiles are explicit per endpoint. (The `openlimits` gateway this
project probed answered `/models` 403 and `/audio/transcriptions` /
`/realtime` 404, so it cannot serve as an STT backend.)

## Browser extension (web dictation)

`extension/` is a Manifest V3 extension for Chrome/Edge:

1. `cd extension && npm install && npm run build`
2. Chrome/Edge → Extensions → Developer mode → **Load unpacked** → select
   `extension/` (the folder containing `manifest.json`).
3. In the extension options, paste the bridge port (default `47321`) and the
   bridge token: tray menu → **Copy bridge token**, then paste. (Upgrading
   from an older build? Old 32-character tokens were guessable, so a fresh
   64-character token is generated on first run — paste the new one.)
4. Focus any input/textarea/contenteditable, press `Ctrl+Shift+G` or the
   toolbar button, speak, press again. Text inserts at the caret.

DOM insertion strategies, in order: `execCommand("insertText")`, then the
native value setter + `InputEvent` (React/Vue-friendly), then for
contenteditable a cancelable `beforeinput` or a caret text-node splice
(never `innerHTML`). Canvas editors (e.g. Google Docs) reply
`unsupported-editor` and gptype falls back to OS-level injection or clipboard.

## Insertion behavior (desktop)

1. Extension DOM insert when a browser editor is connected (~800 ms window).
2. Unicode `SendInput` typing.
3. Clipboard paste with sequence-guarded restore of your previous clipboard.
4. Clipboard-only + tray notice — always when the target window is elevated
   (UIPI blocks synthetic input) or focus moved away from the capture target.

gptype never steals focus, never activates its overlay, and never runs
elevated by default.

## Privacy invariants

- Logs are redacted: no audio, transcripts, API keys, or bridge tokens are
  written to logs/config files.
- Secrets live in Windows Credential Manager (service `gptype`) or env vars,
  never in `config.toml`.
- The extension bridge binds `127.0.0.1` only, requires a per-install
  256-bit token from the OS random generator (compared in constant time),
  validates the `Host` header exactly (no `127.0.0.1.evil.com`), refuses any
  connection whose `Origin` is a web page (only browser extensions may
  connect), and caps payloads at 64 KiB. If a secure token cannot be created
  the bridge stays off rather than falling back to a weak one.
- Dictated text goes only to the window you started dictating in. If you
  switch windows before it is ready, it goes to the clipboard instead.
- Recordings are bounded (10 min / 25 MB) and held in memory; nothing is
  uploaded except to the provider you selected.

## Compatibility notes

- Works in: Notepad, Word, VS Code, browsers (inputs, textareas,
  contenteditable editors), terminals, Slack/Discord-style fields.
- Falls back to clipboard-only: elevated windows, secure desktop/UAC prompts
  (not automatable), some canvas editors, remote-desktop sessions.
- Manual smoke: launch → tray → `Ctrl+Alt+D` in Notepad with provider `mock`
  → type `hello from the mock transcriber` appears at the caret. Then repeat
  in Chrome with the extension loaded.

## Official-app spike checklist (optional)

See `docs/spike-m0.md`: test the official ChatGPT app's
**Settings → Voice → "Dictate in other apps"** global hotkey in Notepad,
Chrome, and VS Code (watch for the paste-race bug in openai/codex#37593 and
the hotkey-loss regression #46452), and verify the private-endpoint shape from
the reference project before implementing the bridge provider.

## Development

```powershell
cargo test --workspace        # Rust tests (real-API tests are #[ignore]d)
cargo clippy --workspace -- -D warnings
cd extension && npm install && npm run build && npm run typecheck
```

CI (`.github/workflows/ci.yml`) runs fmt/clippy/test + extension build on
`windows-latest`. Packaging skeletons live in `packaging/` (NSIS/WiX);
code signing is a documented TODO before any public release binary.

## License

MIT — see `LICENSE` if present, otherwise all rights reserved by the author
until packaging lands.
