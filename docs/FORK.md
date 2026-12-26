# Neulus fork

This fork of [SimoHypers/limusic](https://github.com/SimoHypers/limusic) adds what Limusic needs to
be usable in South Korea, plus AI lyric translation. Everything is additive so upstream keeps
merging cleanly: fork code lives in its own files, and upstream files only carry short hook lines
marked `Fork`.

| Where | What |
|---|---|
| `src-tauri/src/recs/`, `crates/innertube/src/web_fallback.rs` | Region fallback: radio/autoplay, song search, home |
| `src-tauri/src/ai/`, `sidecar/` | AI lyric translation through [pi-ai](https://github.com/earendil-works/pi/tree/main/packages/ai) |
| `src-tauri/src/downloads/` | Song downloading, configurable paths/formats/metadata tagging, offline playback, and auto-download |
| `src-tauri/src/menubar.rs`, `ui/src/lib/fork/MenuBarPlayer.svelte` | macOS menu bar player: a click on the icon opens a Liquid Glass card, the song's title can show next to the icon |
| `src-tauri/src/listentogether/`, `ui/src/lib/fork/ListenAlongSettings.svelte` | Always-open Listen Together room, with a "Listen along" button on the Discord card that opens it in the installed app |
| `crates/translation-cache/` | Optional shared translation cache server |
| `crates/lyric-align/`, `src-tauri/src/align/` | On-device lyrics timing: word-times lyrics by listening, and can pick the provider whose lyrics fit the song |
| `ui/src/lib/fork/` | Fork settings, lyric translate control, fork strings (en, ko) |
| `src-tauri/src/glass.rs`, `ui/src/lib/fork/glass.svelte.ts`, `.theme-glass` in `ui/src/routes/layout.css` | Liquid Glass theme (macOS 26+) |
| `src-tauri/tauri.fork.conf.json` | Bundles the AI sidecar; points the updater at this fork |
| `.github/workflows/fork-*.yml` | Fork CI |

## What breaks in Korea, and what the fork does about it

YouTube Music is Premium-only in Korea. Signed out or on a free account, its API still answers but
leaves most of the music out (checked from a Korean IP, 2026-11-28):

| Surface | YouTube Music answers | Fork fallback |
|---|---|---|
| Radio, autoplay (`next` with `RDAMVM…`) | only the seed song | YouTube's own mix (WEB client, same `RDAMVM` id) with every row re-read through YouTube Music for clean title/artist; then Deezer, Last.fm, ListenBrainz |
| Song search | "no results"; the unfiltered search has only artists, albums and videos tagged as podcast episodes | Deezer and MusicBrainz find the song, the resolver maps it to a YouTube video (album page → song search → YouTube video search) |
| Home, Explore, Charts, Moods, New releases | "YouTube Music is only available to Premium members" | Discover home from your local history, similar artists and charts |
| Artist page | albums and singles, no songs shelf | Top Songs shelf built from Deezer top tracks + the artist's own `MPRE…` releases |
| Curated `RDCLAK…` playlists | empty | Hydrated via YouTube's WEB client (`browse`/`next`) and bare YouTube Music `next` per track |
| Albums, `PL…` playlists, playback | work | — |

Fallbacks only run when YouTube Music comes back empty, so the app behaves exactly like upstream
anywhere YouTube Music works. **Settings ▸ Region & recommendations** sets the mode (Auto, Prefer
third-party, Off) and the source order.

## AI lyric translation

The Rust side (`src-tauri/src/ai/`) talks to `limusic-ai`, a small Bun-compiled program
(`sidecar/`) wrapping pi-ai, over JSON lines on stdin/stdout. pi-ai brings every provider and their
logins, including **Sign in with ChatGPT** (Plus/Pro subscription), Claude Pro/Max, GitHub
Copilot, Gemini and plain API keys. Credentials stay in `<app data>/ai/auth.json`.

Translations are cached per lyric and model: the lyric id is the SHA-256 of its normalised lines,
so the same lyric from any source or video shares one translation. The local cache is SQLite; the
shared cache is the optional server below, so friends don't pay twice for the same song.

## Lyrics timing

**Settings ▸ Lyrics timing**. A phone recognizer ([`neulus/affogato`](https://huggingface.co/neulus/affogato):
the Whisper-small encoder with a phone head, exported to ONNX) listens to the
playing song on this device and times its lyrics word by word. It runs on karaoke's ONNX Runtime
(downloaded alone if karaoke never was) on the processor, or a graphics card: DirectML on
Windows and WebGPU on Linux and Apple Silicon, with CoreML as the Mac fallback.

- **Word sync:** off, plain text only, plain and line-synced lyrics, or all lyrics including those
  that already have word timing. If average confidence across sung lines is below 0.2, the
  entire song keeps its original timing. Plain text has no timing to fall back to.
- **Auto-select lyrics:** every other enabled provider's lyrics are fetched while the song
  is being listened to, and scored against the audio (forced-alignment fit, with a greedy phone
  edit distance as a wrong-song gate). The lyric on screen is timed first and stays unless it is
  another song, or another provider has *different* words (over 10% of phones) that fit clearly
  better than the shown words, or another provider's copy of them, do; an ad-lib more or less never
  switches, so the translation and the view don't reset mid-song for nothing. Once per song; a
  source picked by hand is never overridden. Open the lyrics source menu to see **Auto-sync**
  above the manual timing controls, retry a failed sync, or open timing settings.
- **Keep lines together** (on by default): after the first alignment, each line's phones get a
  small boost where most of that line landed (its 20th–80th percentile ± 2 s) and the lyric is
  aligned twice more, so a word thrown far from the rest of its line is pulled back. On
  JamendoLyrics and JamendoLyrics++ word starts were off by 109 and 204 ms on average instead of
  132 and 273 ms. Off and on are cached separately, so switching re-times songs.
- **Model:** a folder, or a Hugging Face `owner/name[@revision]` downloaded on first use
  (default: [`neulus/affogato`](https://huggingface.co/neulus/affogato)); the folder wins when
  both match. Precision fp32 / fp16 / int8 / q4 (automatic: fp16 on a graphics card, int8 on the
  processor).

Lyrics become phones with tinyg2p (English, German, French, Spanish, Italian, Portuguese, Korean),
IPADIC (Japanese), pinyin (Chinese) and uroman for everything else. Results are cached per video
and lyric in the `align_cache` table; the model's frame scores for the last 40 songs are kept on
disk, so a changed lyric is re-timed without listening again. Nothing is uploaded.

## Liquid Glass theme

**Settings ▸ Appearance ▸ Liquid Glass**, offered on macOS 26 and later only. `glass.rs` inserts a
native `NSGlassEffectView` beneath the webview via `objc2`: titlebar, sidebar and the frame around
the page are see-through to it, the page is a tinted translucent glass pane inside it, and the
player bar, panels, dialogs and menus float above as glass. The main window stays opaque under
every other theme; `glass.rs` makes it transparent only while the theme is on. The mini player
gets its own glass card.

## Building

Prerequisites are upstream's ([BUILD-PLATFORMS.md](BUILD-PLATFORMS.md)) plus [Bun](https://bun.sh)
(version in `sidecar/.bun-version`).

```bash
(cd ui && pnpm install && pnpm build)
(cd sidecar && bun install && bun run build)   # → src-tauri/binaries/limusic-ai-<target>
cargo tauri build --config src-tauri/tauri.fork.conf.json
```

`cargo tauri dev` needs no sidecar build: a debug build runs `sidecar/src/main.ts` with `bun`
directly. To run `target/debug/limusic-app` directly without a running Vite dev server (`pnpm dev`),
compile with `--features tauri/custom-protocol` so `ui/build` is embedded.
`LIMUSIC_AI_SIDECAR=/path/to/limusic-ai` overrides the sidecar lookup.

## CI and releases

`fork-builds.yml` drives upstream's three platform workflows:

- every push to `master` makes dry-run builds; installers are attached to the platform runs as
  artifacts;
- pushing a tag `vX.Y.Z` (matching `tauri.conf.json` and `Cargo.toml`) publishes the release and
  attaches macOS, Windows and Linux builds plus the updater manifest;
- **Actions ▸ Fork builds ▸ Run workflow** does either by hand.

Repo secrets: `TAURI_SIGNING_PRIVATE_KEY` and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` (the fork's own
updater key; its public half is in `tauri.fork.conf.json`), optionally `LASTFM_API_KEY` and
`LASTFM_API_SECRET`. Repo variable, optional: `LIMUSIC_TRANSLATION_CACHE_URL`, the shared cache the
builds use by default.

`fork-checks.yml` tests the sidecar on all three OSes; upstream's `checks.yml` covers the Rust and
UI side.

## Shared translation cache server

```bash
cargo run -p translation-cache            # plain HTTP on 0.0.0.0:8787
docker build -f crates/translation-cache/Dockerfile -t limusic-translation-cache .
```

Environment: `PORT`, `BIND`, `DB_PATH`, `WRITE_TOKEN` (when set, uploads need it; put the same
token in the app's settings), `POST_PER_HOUR`, `TRUST_PROXY=1` behind Cloudflare/a proxy. Put TLS
in front of it the same way as the Listen Together relay (Cloudflare Tunnel, Tailscale Funnel).

## Merging upstream

```bash
git fetch upstream
git merge upstream/classic       # the Tauri app; their master is the native app since 2.0.0
```

Conflicts, if any, come from the hook lines marked `Fork` in upstream files; keep both sides.
