// The macOS menu bar player (fork): typed wrappers for `src-tauri/src/menubar.rs`. Opening it is
// Rust's job (a click on the status item), so there is no `open` here.
import { invoke } from '@tauri-apps/api/core';

/** The card's height in CSS pixels, which are the window's points: zoom never applies here. */
export const menubarResize = (height: number, animate: boolean) =>
	invoke<void>('menubar_resize', { height, animate });
export const menubarHide = () => invoke<void>('menubar_hide');
/** Light or dark glass; `null` follows the system. */
export const menubarAppearance = (dark: boolean | null) =>
	invoke<void>('menubar_appearance', { dark });
