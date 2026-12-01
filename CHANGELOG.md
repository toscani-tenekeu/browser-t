# Changelog

All notable changes are listed here. Versions follow [Semantic Versioning](https://semver.org).

## [Unreleased]

## [0.5.2] - 2026-12-01
### Changed
- CI: bound the apt install step so it cannot hang (#47)
- Write Xauthority with FamilyWild so a hostname change can't lock out X clients (#45)
- README: clearer headline (#43)
## [0.5.1] - 2026-11-29

### Fixed
- Quality menu: simpler and cleaner, with a short note for files that only have their original quality.
## [0.5.0] - 2026-11-29

### Added
- A "Stop video" button (bottom left) that shows only while a video plays in the stream.
## [0.4.1] - 2026-11-29

### Fixed
- Loading shows only a spinner and a word; the video player's own buffering indicator is no longer covered.
## [0.4.0] - 2026-11-29

### Added
- "Play in the stream": play a saved video on the server through the adaptive browser stream. It's lighter for slow connections and never buffers.
- The speed meter also shows on the watch page, with the video's own download speed.

## [0.3.0] - 2026-11-29

### Added
- Quality menu on the watch page, from 144p to 4K, for videos from YouTube, Twitch, TikTok and similar sites. It switches without stopping playback.

## [0.2.0] - 2026-11-29

### Added
- Watch page: plays the original video in your own player, with search, a library, resume and YouTube shortcuts.
- YouTube, Twitch (live, VODs, clips) and TikTok, plus live relay without saving.
- Auto quality from a speed test, and a buffered player that stays close to live.
- Downloads manager: files, video pages and torrents (video files only), with pause, resume and delete from disk.
- Sound for files whose audio browsers can't play (AC-3, DTS), with a language choice.
- Speed meter, monthly server bandwidth, minimal toolbar and settings.
- Built-in updates from GitHub releases.

### Changed
- Sharper browsing: pixel-perfect screen size and constant-quality encoding.

## [0.1.0] - 2026-11-29

### Added
- First release: remote Chrome over WebRTC, server-side downloads and one-password sign-in.

[Unreleased]: https://github.com/toscani-tenekeu/browser-t/compare/v0.4.0...HEAD
[0.4.0]: https://github.com/toscani-tenekeu/browser-t/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/toscani-tenekeu/browser-t/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/toscani-tenekeu/browser-t/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/toscani-tenekeu/browser-t/releases/tag/v0.1.0
