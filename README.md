# youtube-music-native

A native YouTube Music desktop client written entirely in Rust, with no embedded browser for browsing or playback.
It replaces the WebView-based [youtube-music-rust](https://github.com/StonkyWasTaken/youtube-music-rust) app.

The interface is drawn with [Slint](https://slint.dev), audio is decoded with symphonia and played through cpal, and the
YouTube Music API is called directly.

## Getting the app

- **Windows**: download `youtube-music.exe` from the [latest release](../../releases/latest) and run it.
  Every push to `main` publishes a new `build-N` release from GitHub Actions.

### Updates

Copies downloaded from the releases update themselves. A few seconds after start, and every six hours, the app
asks GitHub for the latest release. When its build number is higher, the app downloads the new exe next to itself,
checks it against the published SHA-256 and swaps the files (the old one is kept as `youtube-music.exe.old` until the
next start). A **Restart to update** button then appears in the sidebar. Settings › About has **Check now** and a
switch to turn background downloads off. Keep the exe in a folder you can write to (not `Program Files`).
Copies built locally have no build number and never update themselves.
- **From source**: `cargo run --release -p ytm-app`. On Linux, first install the libraries listed in `.github/workflows/ci.yml`.

Most songs are resolved directly through YouTube's player API. When that fails, the app downloads
[yt-dlp](https://github.com/yt-dlp/yt-dlp) (and [Deno](https://deno.com) if yt-dlp needs it) from their GitHub releases
and checks them against the published checksums.

## Features

- Home, Explore (moods and genres), search with suggestions and filters, albums, playlists, artists and your library.
- Player bar, up-next queue with shuffle and repeat, and a Now playing page with large artwork, lyrics and the queue.
- Radio for any song, album, playlist or artist; the queue keeps growing with similar songs.
- Gapless playback with preloading of the next song. Songs are cached on disk, so replays start instantly.
- Like and dislike, saved to your account when you are signed in.
- Five themes (Midnight, OLED black, Ocean, Forest, Light), three layouts (Classic, Compact, Focus) and an accent color taken from the album art.
- Keyboard: Space play/pause, ←/→ seek 10 s, Ctrl+←/→ previous/next, ↑/↓ volume, M mute, S shuffle, R repeat,
  Ctrl+L like, Ctrl+F or Ctrl+K search, Esc back.

### Plugins

Turn them on and off in **Settings → Plugins**.

| Plugin | What it does |
| --- | --- |
| Media keys and system controls | Media keys and the Windows media flyout and lock screen controls; MPRIS on Linux. |
| Discord Rich Presence | Shows the current song, with artwork and time, on your Discord profile. |
| Synced lyrics | Time-synced lyrics from LRCLIB, falling back to YouTube Music's lyrics. |
| SponsorBlock | Skips intros, outros and non-music parts of music videos. |
| Notifications | A system notification when the song changes. |
| ListenBrainz scrobbler | Sends what you listen to to ListenBrainz (needs your user token). |
| Skip disliked songs | Skips songs you disliked. |
| Autoplay | Keeps playing similar songs when the queue ends. |
| Resume last session | Restores the queue and position, paused, when the app starts. |
| Ambient mode | A soft, blurred version of the artwork behind the Now playing page. |
| Clock | Shows the time in the sidebar. |
| Local control API | An HTTP API on `127.0.0.1:26538` for stream decks and scripts, see below. |

**Playback** settings cover crossfade (0–12 s, equal power), volume normalization from YouTube's loudness data, mono audio
and the size of the song cache. **Equalizer** has 10 bands and presets.

The local API accepts `GET /api/v1/song`, and `POST` to `/api/v1/play`, `/pause`, `/toggle-play`, `/next`, `/previous`,
`/seek-to` with `{"seconds": 42}` and `/volume` with `{"volume": 0-100}`.

## Signing in

**Settings → Account → Sign in with Google** opens a small login window. When the sign-in is done, the window closes and
the app keeps only the `music.youtube.com` session cookies. On Windows they are encrypted with DPAPI, so only your Windows
user can read them. **Sign out** deletes them. If the window does not work, you can paste the `Cookie` header of a signed-in
`music.youtube.com` request from your browser's developer tools instead.

## Where things are stored

| What | Windows | Linux |
| --- | --- | --- |
| Settings | `%APPDATA%\YouTube Music Native\config` | `~/.config/youtubemusicnative` |
| Account, last session, yt-dlp | `%LOCALAPPDATA%\YouTube Music Native\data` | `~/.local/share/youtubemusicnative` |
| Song cache | `%LOCALAPPDATA%\YouTube Music Native\cache\songs` | `~/.cache/youtubemusicnative/songs` |

## Workspace

- `crates/ytm-core`: the API client. It speaks the same InnerTube API as the web player (`WEB_REMIX` client). Parsers are lenient: a layout change drops an item or a field instead of failing the page.
- `crates/ytm-stream`: finds and downloads the audio stream (InnerTube player API first, yt-dlp as fallback) into the song cache.
- `crates/ytm-audio`: decoder, mixer (gapless, crossfade, normalization, equalizer) and the audio output thread.
- `crates/ytm-app`: the desktop app (`youtube-music`).
- `crates/ytm-cli`: the `ytm` developer tool for trying the client from a terminal.

## Developer CLI

```sh
cargo run -p ytm-cli -- search daft punk --songs
cargo run -p ytm-cli -- album MPREb_K8qWMWVqXGi
cargo run -p ytm-cli -- artist UCRr1xG_2WIDs18a6cIiCxeA
cargo run -p ytm-cli -- queue 4D7u5KF7SP8 --more
cargo run -p ytm-cli -- lyrics 4D7u5KF7SP8
cargo run -p ytm-cli -- stream 4D7u5KF7SP8 --download
cargo run -p ytm-cli -- play 4D7u5KF7SP8
```

Add `--json` for the parsed data and `--hl ro --gl RO` for another language and region.

## Tests

`cargo test` runs the parsers against responses recorded from the live API in `crates/ytm-core/tests/fixtures`, and the
mixer against short test tones. When YouTube changes a layout, record a new response, add it as a fixture and adjust the parser.

## Notes

Playing streams directly skips YouTube's ads, which is against YouTube's terms of service. Use it at your own risk with your own account.
