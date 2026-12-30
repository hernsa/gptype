# M0 Spike Notes

## Toolchain (verified 2026-12-30)

- rustup present via winget (`Rustlang.Rustup 1.29.3`) but `~/.cargo/bin`
  proxies were not created; toolchain lives at
  `~/.rustup/toolchains/stable-x86_64-pc-windows-gnu/bin`
  (`cargo 1.99.1`, `rustc 1.99.1`).
- GNU toolchain builds and runs a hello-world binary on this box.
  MSVC link tools absent (`vswhere` missing, no `cl`); VS Build Tools
  install kicked off in background.
- **Decision:** develop on GNU now; switch default toolchain to
  `stable-x86_64-pc-windows-msvc` before M5 packaging (CI uses MSVC).
  Plan's Tech Stack stays MSVC-targeted; local GNU is a dev convenience.

## Official global dictation (user-run checklist)

The installed ChatGPT/Codex app (26.1218) has a global dictation feature
not clearly documented publicly. Owner test:

1. Open ChatGPT → Settings → Voice → enable "Dictate in other apps".
2. Note hold-to-talk and toggle hotkey defaults (build-dependent:
   `Ctrl+M` / `Ctrl+Alt+M` seen in `openai/codex#27296`).
3. Focus Notepad → press hotkey → speak a sentence → verify text lands.
4. Repeat in a Chrome text input and in VS Code.
5. Known-breakage watch: `openai/codex#37593` (paste silently fails,
   rapid start/cancel), `#46452` (hotkey + overlay gone after update).

Outcome is recorded here by the owner; either way gptype proceeds
(Tasks 3–11 build the reliable path).

## Provider probes (verified 2026-12-30)

- `OPENAI_BASE_URL=https://openlimits.app/v1` is **not** an STT provider:
  `GET /models` → 403, `POST /audio/transcriptions` → 404,
  `GET /realtime` → 404. Excluded; official `api.openai.com` used instead.
- Official API targets: file `gpt-transcribe`
  (`POST /v1/audio/transcriptions`, $0.0045/min), streaming
  `gpt-live-transcribe` (Realtime WS, $0.017/min).

## ChatGPT-bridge provider gate (Task 6)

Pending owner-machine evidence: Codex sign-in token storage location and
private dictation endpoint shape (reference implementation:
`gitgoap/gpt-voice-windows`). If unreachable from this app version,
Task 6 ships an `Unavailable` stub and `openai-file` becomes default.
