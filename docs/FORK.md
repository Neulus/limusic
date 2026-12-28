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
| `crates/translation-cache/` | Optional shared translation cache server |
| `crates/lyric-align/`, `crates/core/src/align/` | On-device lyrics timing: word-times lyrics by listening, and can pick the provider whose lyrics fit the song |
| `crates/core/src/fork.rs` | Starts and stops the fork's engine modules |
| `native/src/ui/fork/` | The fork's screens; strings through `i18n::ft` from `locales/fork/` (en, ko) |
| `native/src/ui/fork/glass.rs`, `native/src/ui/fork/glass/theme.css` | Liquid Glass theme (macOS 26+) |
| `native/src/ui/fork/menubar.rs` | macOS menu bar player: a click on the icon opens a Liquid Glass card, the song's title can show next to the icon |
| `crates/core/src/listentogether/`, `native/src/ui/settings/always_host.rs` | Always-open Listen Together room, with a "Listen along" button on the Discord card that opens it in the installed app |
| `native/build.rs`, `PUBKEY` in `native/src/update.rs` | Point the updater at this fork |
| `.github/workflows/fork-*.yml`, the `Fork` steps in `native.yml` and `native-macos.yml` | Fork CI |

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

**Synced translation** (Settings ▸ AI translation ▸ Synced translation) lights up a translation with
the singing. It needs word-timed lyrics, from the provider or Lyrics timing, and a **word matching**
provider: a classifier model such as TypeSafe's Jev, GPT-6 Luna Decisions or Gemini Decision (the last
through OpenRouter, OpenCode or Vercel). A provider already set up for translating can do both. The app
cuts each line and its translation into phrases, and the classifier picks, for every phrase of the
translation, the phrase of the original it renders. Each phrase lights up while the one it renders is
sung, wherever it stands in the translation, so a line whose word order differs lights up out of order.
Lines are matched ten at a time while the rest is still being translated, so the start of the song
lights up first. Lines that could not be matched stay plain, and a song with any of those is shared
without its matches. Without a word matching provider, a new translation lights up only when a shared
one is already matched. Songs translated before a provider was set stay plain until they are translated
again. Matches are kept with the lyric's letters, not its timing, so they fit any source of the same
lyric. The shared cache server keeps them in an optional `pairs` field, and a translation with pairs
replaces a stored one without; an older server drops them, so update it before the apps.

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

**Settings ▸ Themes ▸ Liquid Glass**, offered on macOS 26 and later only. `glass/mac.rs` puts a
native `NSGlassEffectView` beneath GPUI's view: the titlebar and the frame around the page are
see-through to it, and the sidebar and player bar float above as glass. The main window stays opaque
under every other theme. The mini player gets its own glass card.

## Building

Prerequisites are upstream's ([native/README.md](../native/README.md#build-it-yourself)) plus
[Bun](https://bun.sh) (version in `sidecar/.bun-version`).

```bash
(cd sidecar && bun install && bun run build)   # → sidecar/dist/limusic-ai-<target>
cargo build -p limusic-login
cd native && cargo run
```

A debug build without the compiled sidecar runs `sidecar/src/main.ts` with `bun` directly.
`LIMUSIC_AI_SIDECAR=/path/to/limusic-ai` overrides the sidecar lookup.

## Shared translation cache server

```bash
cargo run -p translation-cache            # plain HTTP on 0.0.0.0:8787
docker build -f crates/translation-cache/Dockerfile -t limusic-translation-cache .
cargo zigbuild --release -p translation-cache --target aarch64-unknown-linux-musl  # one static arm64 file
```

Environment: `PORT`, `BIND`, `DB_PATH`, `WRITE_TOKEN` (when set, uploads need it; put the same
token in the app's settings), `POST_PER_HOUR`, `TRUST_PROXY=1` behind Cloudflare/a proxy. Put TLS
in front of it the same way as the Listen Together relay (Cloudflare Tunnel, Tailscale Funnel).

## Branches

- `gpui` (this one): the app in `native/`, upstream's `dev`. Upstream took the Tauri app out of `dev`
  in 2.0.0-beta.4, and so does this branch.
- `master`: the Tauri app, upstream's `classic`, with its own releases (`vX.Y.Z`).

```bash
git switch gpui
git fetch upstream
git merge upstream/dev
```

Conflicts, if any, come from the hook lines marked `Fork` in upstream files; keep both sides. A fork
feature made on `master` is ported here by hand: its engine half goes to `crates/core`, its UI to
`native/src/ui/fork/`, its strings to `locales/fork/`. Merging `master` would bring the Tauri app back.

Upstream 2.1 translates lyrics too (Google Translate or an OpenAI-style key, `lyrics/translate.rs` and
`settings/translate.rs`). The fork leaves that out for its own AI translation: keep those files, their
settings and the `lyrics_translations` table deleted when merging.

## Releases

The version is the fork's own line, `X.Y.Z-fork.N`, in both `Cargo.toml` and `native/Cargo.toml`, with
`X.Y.Z` the upstream version it is built on (a beta counts as the version it leads to). The updater
only moves to a higher version. A `-fork.N` version is offered to every installed copy; upstream's
Settings ▸ About ▸ Beta versions changes nothing here, as the fork publishes no betas.

`native.yml` and `native-macos.yml` build every push to `gpui` (Linux AppImage, .deb and .rpm, Windows
setup, macOS .dmg and .app.tar.gz, each with `limusic-ai` beside the app). `native-release.yml` makes a
release from those builds, signed with the fork's updater key, as a **draft** prerelease
`native-v<version>` that never becomes the repository's Latest.

```bash
V=2.1.0-fork.1
gh workflow run native-release.yml --repo Neulus/limusic --ref gpui -f version=$V
gh release edit native-v$V --repo Neulus/limusic --notes-file notes.md
scripts/channel.sh publish $V     # publishes the draft and moves the update channel to it
```

Installed copies read `native/latest.json` from this repository (`LIMUSIC_REPO` in `native/build.rs`);
the Tauri app's update check reads the same channel.

Repo secrets: `TAURI_SIGNING_PRIVATE_KEY` and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`, optionally
`LASTFM_API_KEY` and `LASTFM_API_SECRET`. Repo variable, optional: `LIMUSIC_TRANSLATION_CACHE_URL`, the
shared cache the builds use by default.
