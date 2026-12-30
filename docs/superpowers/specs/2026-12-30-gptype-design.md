# gptype — Design

**Goal:** GPT talk-to-text anywhere on Windows — press a hotkey in any app or web
page, speak, get text inserted at the caret. No switching to ChatGPT, no
copy/paste. Not a new speech-to-text engine: a bridge around GPT dictation.

## Providers (pluggable, config-selected)

1. **ChatGPT/Codex sign-in bridge** (default per owner pick). Uses the installed
   ChatGPT/Codex app's sign-in to call its private dictation endpoint
   (reference: `gitgoap/gpt-voice-windows`). Zero API billing. Unofficial:
   endpoint may change/break; ships with an account-risk disclaimer.
2. **Official OpenAI API**. `gpt-transcribe` file transcription first
   (`POST /v1/audio/transcriptions`, $0.0045/min), `gpt-live-transcribe`
   Realtime streaming second ($0.017/min). Needs a real OpenAI key. Note: the
   owner's `openlimits` gateway is not an STT provider (probes: `/models` 403,
   `/audio/transcriptions` 404, `/realtime` 404).
3. **Mock** — deterministic transcripts for tests/CI.

## Spike first (M0)

Test the official built-in: Settings → Voice → "Dictate in other apps" in
Notepad, Chrome, VS Code. It's real but buggy (`openai/codex#37593` paste
races, `#46452` hotkey lost after update). gptype adds reliable hotkeys,
overlay, and insertion on top regardless of spike outcome.

## Shell — pure Rust, no Electron/Tauri/WebView

- `tray-icon` + `muda` tray; `winit`/`softbuffer` `WS_EX_NOACTIVATE` overlay pill
- TOML config; secrets in Windows Credential Manager via `keyring`
- Core is shell-agnostic: dictation state machine lives in `gptype-core`

## Crates (workspace, deps point inward)

| Crate | Responsibility |
|---|---|
| `gptype-core` | State machine: idle→arming→recording→stopping→transcribing→inserting; platform-free |
| `gptype-protocol` | Versioned JSON messages (Rust↔extension); `ts-rs` codegen for TS types |
| `gptype-config` | TOML load/save, provider profile, hotkey chords |
| `gptype-secrets` | Credential Manager get/set; redacted `Debug` |
| `gptype-audio` | `cpal` capture → `rtrb` ring → `rubato` resample (16 kHz WAV / 24 kHz PCM) → `hound` WAV |
| `gptype-stt` | `Transcriber` trait; mock, OpenAI file, OpenAI Realtime, ChatGPT-bridge providers |
| `gptype-hotkey` | `global-hotkey` toggle chords; `handy-keys` LL hook for push-to-talk key-up |
| `gptype-inject` | Unicode `SendInput`, sequence-guarded clipboard paste, focus guard (never steal focus) |
| `gptype-bridge` | axum loopback WebSocket (127.0.0.1 only, per-install token) for the extension |
| `apps/desktop` | Binary: tray, overlay, single-instance, autostart (HKCU Run) |

## Web — MV3 extension (thin client)

Extension owns DOM insertion; Rust owns mic + provider + secrets.
Flow: hotkey/command → `session.start` → Rust records + transcribes →
`transcript.final` → content script inserts at caret. Fallback: Rust OS paste.
Insertion per editor: `execCommand("insertText")` preferred; native value
setter + `InputEvent` for React/Vue inputs; `beforeinput` for
Monaco/CodeMirror/ProseMirror; canvas editors (Google Docs) via OS paste.
No WASM sharing in MVP — protocol types shared via `ts-rs` only.

## Injection priority (desktop)

1. Extension DOM insert (when connected and editor focused)
2. `SendInput` `KEYEVENTF_UNICODE` (chunked, surrogate-safe)
3. Clipboard paste (`Ctrl+V`, modifier cleanup, sequence-guarded restore)
4. Clipboard-only + tray notification (elevated/UIPI targets — never run elevated)

## Privacy / safety invariants

- Logs never contain audio, transcripts, or keys (redacted types).
- Recording bounded by time and size; pending WAVs deleted after success.
- Bridge binds loopback only, token-authenticated, size/rate limited.
- Secure desktop (UAC) is not automatable — copy-only mode applies.

## Milestones

- **M0** Toolchain (rustup + MSVC) + official-dictation spike + provider probes
- **M1** Desktop vertical: mic → WAV → transcript → clipboard, tray, config
- **M2** Injection reliability: PTT hook, overlay, focus guard, autostart
- **M3** Extension bridge + DOM insertion
- **M4** Streaming provider (`gpt-live-transcribe`), settings polish
- **M5** Release: packaging, CI, README

## Testing

Unit (state machine, config, resampler/WAV fixtures, insertion planning,
redaction); `wiremock` provider tests; scripted WebSocket protocol tests;
`#[ignore]` real-API tests; Playwright persistent-context extension tests;
manual Windows compat matrix (Notepad, VS Code, Chrome editors, Terminal,
elevated editor).
