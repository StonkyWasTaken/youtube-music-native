# youtube-music-native

A native YouTube Music desktop client written entirely in Rust, with no embedded browser for browsing or playback.
It replaces the WebView-based [youtube-music-rust](https://github.com/StonkyWasTaken/youtube-music-rust) app.

**Status: early work in progress.** Only the API client and a developer CLI exist so far.

## Plan

| Stage | Part | State |
| --- | --- | --- |
| 1 | `ytm-core`: YouTube Music API client (search, home, album, artist, playlist, queue/radio, lyrics, library, ratings) | ✅ first version |
| 2 | Audio engine: stream resolution through yt-dlp, decoding with symphonia, output with cpal, gapless playback, crossfade, equalizer, loudness normalization | planned |
| 3 | Google sign-in: a short-lived login window for `accounts.google.com` only; cookies stored encrypted with Windows DPAPI | planned |
| 4 | Slint interface: home, search, album, artist, playlist, library, now playing, queue, lyrics | planned |
| 5 | Windows integration and parity: media keys and SMTC, tray, Discord presence, scrobbling, SponsorBlock, updates | planned |

## Workspace

- `crates/ytm-core`: the API client. It speaks the same InnerTube API as the web player (`WEB_REMIX` client). Parsers are lenient: a layout change drops an item or a field instead of failing the page.
- `crates/ytm-cli`: the `ytm` developer tool for trying the client from a terminal.

## Trying it

```sh
cargo run -p ytm-cli -- search daft punk --songs
cargo run -p ytm-cli -- album MPREb_K8qWMWVqXGi
cargo run -p ytm-cli -- artist UCRr1xG_2WIDs18a6cIiCxeA
cargo run -p ytm-cli -- queue 4D7u5KF7SP8 --more
cargo run -p ytm-cli -- lyrics 4D7u5KF7SP8
```

Add `--json` for the parsed data, `--hl ro --gl RO` for another language and region, and
`--api https://youtubei.googleapis.com/youtubei/v1/` to use the alternative API host.
Account commands (`liked`) read a signed-in `Cookie` header from the `YTM_COOKIES` environment variable until the sign-in window exists.

## Tests

`cargo test` parses responses recorded from the live API (signed out, en/US) in `crates/ytm-core/tests/fixtures`.
When YouTube changes a layout, record a new response, add it as a fixture and adjust the parser.

## Notes

Playing streams directly skips YouTube's ads, which is against YouTube's terms of service. Use it at your own risk with your own account.
