# Neulus fork

This fork of [SimoHypers/limusic](https://github.com/SimoHypers/limusic) adds what Limusic needs to
be usable in South Korea, plus AI lyric translation. Everything is additive so upstream keeps
merging cleanly: fork code lives in its own files, and upstream files only carry short hook lines
marked `Fork`.

| Where | What |
|---|---|
| `crates/core/src/recs/`, `crates/innertube/src/web_fallback.rs` | Region fallback: radio/autoplay, song search, home |
| `crates/core/src/ai/`, `sidecar/` | AI lyric translation through [pi-ai](https://github.com/earendil-works/pi/tree/main/packages/ai) |
| `crates/core/src/downloads/` | Song downloading, configurable paths/formats/metadata tagging, offline playback, and auto-download |
| `src-tauri/src/menubar.rs`, `ui/src/lib/fork/MenuBarPlayer.svelte`, `native/src/ui/fork/menubar.rs` | macOS menu bar player: a click on the icon opens a Liquid Glass card, the song's title can show next to the icon |
| `crates/translation-cache/` | Optional shared translation cache server |
| `crates/lyric-align/`, `crates/core/src/align/` | On-device lyrics timing: word-times lyrics by listening, and can pick the provider whose lyrics fit the song |
| `crates/core/src/fork.rs` | Starts and stops the fork's engine modules for both apps |
| `src-tauri/src/fork/` | The Tauri app's commands over those modules |
| `ui/src/lib/fork/` | Fork settings, lyric translate control, fork strings (en, ko) |
| `native/src/ui/fork/` | The native (GPUI) app's fork screens; strings through `i18n::ft` from the same catalogs |
| `src-tauri/src/glass.rs`, `ui/src/lib/fork/glass.svelte.ts`, `.theme-glass` in `ui/src/routes/layout.css`, `native/src/ui/fork/glass.rs` | Liquid Glass theme (macOS 26+) |
| `src-tauri/tauri.fork.conf.json` | Bundles the AI sidecar; points the updater at this fork (the native app reads the same key) |
| `.github/workflows/fork-*.yml`, the `Fork` steps in `native.yml` | Fork CI |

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

The Rust side (`crates/core/src/ai/`) talks to `limusic-ai`, a small Bun-compiled program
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
git merge upstream/master        # or upstream/dev
```

Conflicts, if any, come from the hook lines marked `Fork` in upstream files; keep both sides.

## The native app: the `gpui` branch

Upstream is rewriting the front-end in GPUI (`native/`, on upstream's `feat/gpui-native`), over an
engine split out of `src-tauri` into `crates/core`. The fork follows it on its own branch, `gpui`:

- `gpui` = this fork's `master` + upstream `feat/gpui-native`. The fork's engine modules live in
  `crates/core`, so the Tauri app and the native app run the same fork features; the Tauri app still
  builds and releases from `master` as before.
- Tracking upstream: merge both upstream branches in, one at a time.

  ```bash
  git switch gpui
  git fetch upstream
  git merge upstream/feat/gpui-native
  git merge master                 # the fork's Tauri-side work and upstream/master
  ```

  An upstream file that moved from `src-tauri/src/` to `crates/core/src/` brings its fork hook lines
  with it (git follows the rename); a hook calling a Tauri API needs its core equivalent (`host::App`
  for events, `crate::rt` for tasks).
- `native/Cargo.toml`'s version is the fork's own line, `2.0.0-fork.N`, independent of upstream's
  previews. The updater only moves to a higher version.

### Native releases

`native.yml` builds every push to `gpui` (Linux AppImage, .deb and .rpm, Windows setup, macOS .dmg
and .app.tar.gz, each with `limusic-ai` beside the app). `native-release.yml` makes a release from
that build, signed with the fork's updater key (the secrets above), as a **draft** prerelease
`native-v<version>` that never becomes the repository's Latest, so the Tauri app's channel never
sees it.

```bash
V=2.0.0-fork.1                    # = native/Cargo.toml's version, committed and pushed to gpui
gh workflow run native-release.yml --repo Neulus/limusic --ref gpui -f version=$V
# check the draft, write its notes, then publish it and move the channel to it:
gh release edit native-v$V --repo Neulus/limusic --draft=false --prerelease --latest=false
gh release download native-v$V --repo Neulus/limusic -p latest.json -D /tmp/native-$V
gh release upload native /tmp/native-$V/latest.json --repo Neulus/limusic --clobber
```

The first time, create the channel's pointer release before the upload:

```bash
gh release create native --repo Neulus/limusic --prerelease --latest=false --target gpui \
  --title "Native preview channel" --notes "The native preview builds' update channel. Not a release."
```

Installed native copies read `native/latest.json` from this repository (`native/src/update.rs`,
`LIMUSIC_REPO` in `native/build.rs`); the Tauri app's **Try the new Limusic** installs from the
same channel (`src-tauri/src/native.rs`).
