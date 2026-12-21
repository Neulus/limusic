//! Fork (Neulus/limusic): the fork's own screens and pieces, the native counterpart of
//! `ui/src/lib/fork`. Kept in this folder so upstream merges into `native/` rarely touch them;
//! upstream files only call in here, each call marked `// Fork`.
//!
//! - `ai`: AI lyric translation (Settings tab, the lyrics footer's button, streamed lines).
//! - `align`: lyrics timing on this device (Settings tab, the source picker's sync state).
//! - `downloads`: song downloads (Settings tab, Library's Downloads, menus, badges, the pill).
//! - `recs`: region fallback and recommendations (a Settings section).
//! - `glass`: the Liquid Glass theme on macOS 26 and later.

pub mod ai;
pub mod align;
pub mod downloads;
pub mod glass;
pub mod recs;
