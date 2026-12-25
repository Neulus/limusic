//! Fork: the Liquid Glass theme (`ui/src/lib/fork/glass.svelte.ts`, `src-tauri/src/glass.rs`).
//!
//! The palette is `glass/theme.css`'s `.theme-glass`, read like every other preset's (`theme.rs`). What
//! this adds is the window half and the fills: AppKit's `NSGlassEffectView` under GPUI's view
//! (`mac.rs`), which exists on macOS 26 and later only, the windows made see-through over it, the
//! appearance held to the mode the user forced (the glass tints by AppKit's appearance, which
//! follows the system), and the `--glass-*` fills the shell's surfaces take on it.
//!
//! Where the view can't be shown, the theme is never offered, and a saved one (a restored backup,
//! a profile carried from the web) falls back to Default and is saved so: nothing here touches
//! AppKit then. In the web the shell turns see-through once Rust says the glass is up
//! (`glass-live`); here both happen in one turn, so being on the theme is being on glass.

use std::sync::LazyLock;

use gpui::{
    div, linear_color_stop, linear_gradient, point, prelude::*, px, AnyWindowHandle, App,
    Background, BoxShadow, Context, Div, Global, Hsla, Pixels, Rgba, Window,
};
use gpui_component::ActiveTheme as _;
use limusic_core::db::Db;

use crate::theme;

#[cfg(target_os = "macos")]
mod mac;

pub(crate) const INK_WASH: f32 = 0.14;

/// The preset's id, as the web and `native_theme` keep it.
pub const ID: &str = "glass";

/// Liquid Glass can be shown on this machine: macOS 26 or later. Asked once.
pub fn supported() -> bool {
    #[cfg(target_os = "macos")]
    static SUPPORTED: LazyLock<bool> = LazyLock::new(mac::supported);
    #[cfg(not(target_os = "macos"))]
    static SUPPORTED: LazyLock<bool> = LazyLock::new(|| false);
    *SUPPORTED
}

/// For the theme picker and `theme::apply` (`themeOffered`): every preset but Liquid Glass, which
/// only where it can be shown.
pub fn offered(id: &str) -> bool {
    id != ID || supported()
}

/// The preset `theme::apply_saved` draws: the saved one, or Default. A saved Liquid Glass this
/// machine can't show is replaced by Default and saved so, as the web's fallback applies Default.
pub fn saved_preset(db: &Db) -> String {
    preset_on(db, supported())
}

fn preset_on(db: &Db, supported: bool) -> String {
    match db.get_setting(theme::THEME_KEY) {
        Some(id) if id == ID && !supported => {
            db.set_setting(theme::THEME_KEY, "default");
            "default".into()
        }
        Some(id) => id,
        None => "default".into(),
    }
}

// --- The fills ----------------------------------------------------------------------------------

/// The `--glass-*` tokens of `glass/theme.css` in one mode: what the shell's surfaces take while the
/// theme is on. `theme::apply` keeps it in `theme::Extra`; [`look`] reads it.
#[derive(Clone)]
pub struct Look {
    /// `--glass-fill`: the sidebar, the player bar, cards on the page.
    pub fill: Hsla,
    /// `--glass-fill-strong`: lenses over artwork, menus.
    pub fill_strong: Hsla,
    /// `--glass-page`: the page's own tint.
    pub page: Hsla,
    /// `--glass-sheen`: its angle and its stops.
    sheen: (f32, Vec<(Hsla, f32)>),
    /// `--glass-rim`: the bright edge, inset.
    rim: Vec<BoxShadow>,
    /// `--glass-drop`: the soft shadow under a floating pane.
    drop: Vec<BoxShadow>,
    /// The theme's `--shadow-md`, under a lens.
    shadow_md: Vec<BoxShadow>,
    /// ThemeMock.svelte's wallpaper under the preview: wash, the two lights, the base.
    wallpaper: [Hsla; 4],
}

pub(crate) const CSS: &str = include_str!("glass/theme.css");

impl Look {
    /// The fills in light or dark, read out of `glass/theme.css` once each.
    pub(crate) fn get(dark: bool) -> Option<Look> {
        static LOOKS: LazyLock<[Option<Look>; 2]> =
            LazyLock::new(|| [Look::read(false), Look::read(true)]);
        LOOKS[dark as usize].clone()
    }

    fn read(dark: bool) -> Option<Look> {
        let mut all = block(CSS, ".theme-glass");
        let mut mock = colours(CSS, ".mock.theme-glass");
        if dark {
            all.extend(block(CSS, ".dark.theme-glass"));
            mock = colours(CSS, ".mock.theme-glass.dark");
        }
        let get = |name: &str| all.iter().rev().find(|(n, _)| n == name).map(|(_, v)| v.as_str());
        let c = |name: &str| get(name).and_then(theme::literal_color);
        let (sheen, rim, drop) = (get("glass-sheen")?, get("glass-rim")?, get("glass-drop")?);
        let shadow_md = get("shadow-md")?;
        // `linear-gradient(wash, wash), radial(.. light ..), radial(.. light ..), base`.
        let [wash, _, one, two, base] = mock.try_into().ok()?;
        Some(Look {
            fill: c("glass-fill")?,
            fill_strong: c("glass-fill-strong")?,
            page: c("glass-page")?,
            sheen: gradient(sheen).filter(|(_, s)| s.len() >= 2)?,
            rim: shadows(rim)?,
            drop: shadows(drop)?,
            shadow_md: shadows(shadow_md)?,
            wallpaper: [wash, one, two, base],
        })
    }

    /// `fill` with the sheen over it (`background-color` under `background-image`), as one
    /// gradient over the sheen's first run.
    // shortcut: GPUI's gradients have two stops, so the sheen's faint glow at the far corner (its
    // last two stops) is left out; the bright run from the lit corner is what reads as glass.
    pub fn sheened(&self, fill: Hsla) -> Background {
        let (angle, stops) = &self.sheen;
        let (a, b) = (stops[0], stops[1]);
        linear_gradient(
            *angle,
            linear_color_stop(over(fill, a.0), a.1),
            linear_color_stop(over(fill, b.0), b.1),
        )
    }

    /// The rim alone.
    pub fn rim(&self) -> Vec<BoxShadow> {
        self.rim.clone()
    }

    /// The rim and the drop: a pane floating in the window's glass.
    pub fn floating(&self) -> Vec<BoxShadow> {
        self.rim.iter().chain(&self.drop).cloned().collect()
    }
}

/// The glass fills while Liquid Glass is the theme, None under any other.
pub fn look(cx: &App) -> Option<&Look> {
    theme::extra(cx).glass.as_ref()
}

/// `top` laid over `under`, both possibly translucent (CSS's source-over). `Hsla::blend` keeps the
/// lower colour's alpha, which is wrong for two translucent layers.
pub(crate) fn over(under: Hsla, top: Hsla) -> Hsla {
    let (u, t) = (Rgba::from(under), Rgba::from(top));
    let a = t.a + u.a * (1. - t.a);
    if a <= 0. {
        return Hsla::transparent_black();
    }
    let mix = |t_: f32, u_: f32| (t_ * t.a + u_ * u.a * (1. - t.a)) / a;
    Rgba { r: mix(t.r, u.r), g: mix(t.g, u.g), b: mix(t.b, u.b), a }.into()
}

// The rem sizes the fork's CSS gives the panes, in the app's pixels.
/// `margin: .5rem`: what each pane keeps from the frame and from the next one.
const GAP: f32 = 8.;
/// The sidebar's `border-radius: 1.125rem`.
const RAIL_R: f32 = 18.;
/// The page's `border-radius: .875rem`.
const PAGE_R: f32 = 14.;
/// The player bar's `border-radius: 1.375rem`.
const BAR_R: f32 = 22.;
/// A song row's `border-radius: .5rem`.
const ROW_R: f32 = 8.;
/// A section title's `font-size: 1.375rem`.
const HEADING_PX: f32 = 22.;

/// The window's own fill: clear under glass, so the glass shows round the panes
/// (`[data-app-shell]` and the titlebar, `background: transparent`).
pub fn frame(bg: Hsla, cx: &App) -> Hsla {
    if look(cx).is_some() {
        Hsla::transparent_black()
    } else {
        bg
    }
}

/// The titlebar under glass: clear, the window's glass showing through it
/// (`header[data-tauri-drag-region]`). The kit's bar mixes its fill from two tokens, so it is
/// cleared here rather than by them.
pub fn title_bar<E: Styled>(bar: E, cx: &App) -> E {
    if look(cx).is_some() {
        bar.bg(Hsla::transparent_black())
    } else {
        bar
    }
}

/// The sidebar under glass: a pane of glass floating in the window's, held off the frame and the
/// page (`[data-nav-rail]`, as Finder and Music draw theirs on macOS 26). `rail` is the sidebar's
/// whole-size root; the gap goes round it.
pub fn rail<E: Styled + IntoElement>(rail: E, cx: &App) -> Div {
    let Some(g) = look(cx) else { return div().size_full().child(rail) };
    div().size_full().px(px(GAP)).pb(px(GAP)).child(
        rail.border_color(Hsla::transparent_black())
            .rounded(px(RAIL_R))
            .bg(g.sheened(g.fill))
            .shadow(g.floating()),
    )
}

/// The page under glass: a pane inset from the frame, its rim and drop round it
/// (`[data-app-main]`).
// shortcut: the web tints the page `--glass-page` over the window's glass; here it stays solid
// `--background`. GPUI has no backdrop blur, and the pages lean on solid fills (pinned headers,
// the hover layer's lit copies, D24) that would show as bands on a see-through pane. macOS 26's
// own Music and Finder draw the content beside a glass sidebar solid too.
pub fn page<E: Styled>(page: E, cx: &App) -> E {
    let Some(g) = look(cx) else { return page };
    page.mr(px(GAP)).mb(px(GAP)).rounded(px(PAGE_R)).bg(cx.theme().background).shadow(g.floating())
}

/// The now-playing view under glass: the page's own corners (`[data-np-view]`).
pub fn np_view<E: Styled>(view: E, cx: &App) -> E {
    if look(cx).is_none() {
        return view;
    }
    view.rounded(px(PAGE_R))
}

/// The player bar's card under glass: a capsule of glass at the window's foot
/// (`[data-player-bar]`). Its fill is laid over the page's colour: the card stays solid so the
/// page under it never shows through (D47), GPUI having no blur to frost it with.
pub fn capsule<E: Styled>(card: E, cx: &App) -> E {
    let Some(g) = look(cx) else { return card };
    let fill = over(cx.theme().background, g.fill);
    card.rounded(px(BAR_R))
        .border_color(Hsla::transparent_black())
        .bg(g.sheened(fill))
        .shadow(g.floating())
}

/// The play button on a card under glass: a lens of glass on the artwork (`[data-card-play]`),
/// else the primary. Its glyph takes [`lens_ink`].
pub fn lens<E: Styled>(button: E, primary: Hsla, cx: &App) -> E {
    match look(cx) {
        Some(g) => {
            let shadow = g.rim.iter().chain(&g.shadow_md).cloned().collect();
            button.bg(g.sheened(g.fill_strong)).shadow(shadow)
        }
        None => button.bg(primary).shadow_lg(),
    }
}

/// The card play button's glyph: in ink on the glass lens, else on the primary's own.
pub fn lens_ink(on_primary: Hsla, cx: &App) -> Hsla {
    if look(cx).is_some() {
        cx.theme().foreground
    } else {
        on_primary
    }
}

/// The player bar's play button: under glass a plain glyph in ink whose fill shows only under
/// the pointer, the way Apple's transport is drawn (`[data-player-bar] button[data-play-button]`);
/// the primary otherwise.
pub fn play_button(
    button: gpui_component::button::Button,
    cx: &App,
) -> gpui_component::button::Button {
    use gpui_component::button::ButtonVariants as _;
    if look(cx).is_some() {
        button.ghost()
    } else {
        button.primary()
    }
}

/// The ink of the play button's glyph: see [`play_button`].
pub fn play_ink(on_primary: Hsla, cx: &App) -> Hsla {
    if look(cx).is_some() {
        cx.theme().foreground
    } else {
        on_primary
    }
}

/// A sidebar entry's glyph colour and its open bar's growth under glass: macOS's source list
/// draws its symbols in the accent and marks the open entry with a plate alone
/// (`[data-nav-rail] nav svg`, `[data-nav-indicator] { display: none }`).
pub fn nav_glyph(ink: Hsla, grow: f32, cx: &App) -> (Hsla, f32) {
    match look(cx) {
        Some(_) => (cx.theme().primary, 0.),
        None => (ink, grow),
    }
}

/// A sidebar entry under glass: its label in the sidebar's ink, the open one on the sidebar's
/// grey plate in semibold (`[data-nav-rail] nav a[data-nav-active]`). `lit` is how open it is.
pub fn nav_item<E: Styled>(item: E, lit: f32, cx: &App) -> E {
    if look(cx).is_none() {
        return item;
    }
    let theme = cx.theme();
    let item = item.text_color(theme.sidebar_foreground).bg(theme.sidebar_accent.opacity(lit));
    if lit > 0.5 {
        item.font_weight(gpui::FontWeight::SEMIBOLD)
    } else {
        item
    }
}

/// A song row's hover under glass: grey, as Music's, not the accent's wash (`[data-track-row]`).
pub fn row_wash(wash: Hsla, cx: &App) -> Hsla {
    if look(cx).is_some() {
        cx.theme().muted
    } else {
        wash
    }
}

/// A song row's corners.
pub fn row_radius(radius: Pixels, cx: &App) -> Pixels {
    if look(cx).is_some() {
        px(ROW_R)
    } else {
        radius
    }
}

/// A section title under glass: the system's title size in bold (`[data-section-heading] h2`).
pub fn heading<E: Styled>(title: E, cx: &App) -> E {
    match look(cx) {
        Some(_) => title.text_size(px(HEADING_PX)).font_weight(gpui::FontWeight::BOLD),
        None => title,
    }
}

/// Whether a section title carries its glyph: not under glass (`[data-section-heading] > svg`).
pub fn heading_glyph(cx: &App) -> bool {
    look(cx).is_none()
}

/// The colour a section title's way to See all takes: the accent under glass.
pub fn see_all(ink: Hsla, cx: &App) -> Hsla {
    if look(cx).is_some() {
        cx.theme().primary
    } else {
        ink
    }
}

// --- Appearance's preview (ThemeMock.svelte) ---------------------------------------------------

/// The preview's window under glass: a miniature can't sit on the real glass, so it gets a
/// wallpaper under a frosted wash. `radius` is the preview's corner.
// shortcut: GPUI has no radial gradient; the wallpaper's two lights run in from opposite corners
// as linear ones.
pub fn mock_window(mock: Div, radius: Pixels, cx: &App) -> Div {
    let Some(g) = look(cx) else { return mock };
    let [wash, one, two, base] = g.wallpaper;
    let (one, two) = (over(one, wash), over(two, wash));
    let layer = |from: Hsla, at: f32, to: Hsla, until: f32| {
        div().absolute().inset_0().rounded(radius).bg(linear_gradient(
            135.,
            linear_color_stop(from, at),
            linear_color_stop(to, until),
        ))
    };
    mock.bg(over(base, wash)).child(layer(one, 0., one.opacity(0.), 0.55)).child(layer(
        two.opacity(0.),
        0.45,
        two,
        1.,
    ))
}

/// The preview's sidebar: a pane of glass (`.mock.theme-glass .side`). `r` is the theme's radius.
pub fn mock_side(side: Div, r: f32, cx: &App) -> Div {
    let Some(g) = look(cx) else { return side };
    side.m(px(5.))
        .border_color(Hsla::transparent_black())
        .rounded(px(r * 1.1))
        .bg(g.sheened(g.fill))
        .shadow(g.rim())
}

/// The preview's page: the page's tint, ringed by a hairline (`.mock.theme-glass .main`).
pub fn mock_main(main: Div, r: f32, border: Hsla, cx: &App) -> Div {
    let Some(g) = look(cx) else { return main };
    main.mr(px(5.)).mb(px(5.)).rounded(px(r * 1.1)).bg(g.page).shadow(vec![BoxShadow {
        color: border,
        offset: point(px(0.), px(0.)),
        blur_radius: px(0.),
        spread_radius: px(0.5),
        inset: false,
    }])
}

/// The preview's player bar: a capsule of glass (`.mock.theme-glass .bar`).
pub fn mock_bar(bar: Div, cx: &App) -> Div {
    let Some(g) = look(cx) else { return bar };
    bar.mx(px(5.))
        .mb(px(5.))
        .py(px(5.))
        .border_color(Hsla::transparent_black())
        .rounded_full()
        .bg(g.sheened(g.fill))
        .shadow(g.rim())
}

// --- The CSS's multi-line values ------------------------------------------------------------------

/// The custom properties of each block whose selector is exactly `selector`, comments dropped and
/// a value that runs over several lines read whole. `theme::rule` reads one line per property.
fn block(css: &str, selector: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for body in bodies(css, selector) {
        for decl in strip_comments(&body).split(';') {
            if let Some((name, value)) =
                decl.trim().strip_prefix("--").and_then(|d| d.split_once(':'))
            {
                out.push((name.trim().to_owned(), value.trim().to_owned()));
            }
        }
    }
    out
}

/// Every `oklch(..)` in `selector`'s blocks, in order.
fn colours(css: &str, selector: &str) -> Vec<Hsla> {
    let text = bodies(css, selector).join(" ");
    let mut out = Vec::new();
    let mut rest = text.as_str();
    while let Some(at) = rest.find("oklch(") {
        let Some(end) = rest[at..].find(')') else { break };
        out.extend(theme::literal_color(&rest[at..=at + end]));
        rest = &rest[at + end + 1..];
    }
    out
}

/// The text inside each `selector {` .. `}` block, its lines joined.
fn bodies(css: &str, selector: &str) -> Vec<String> {
    let head = format!("{selector} {{");
    let mut out = Vec::new();
    let mut lines = css.lines();
    while let Some(line) = lines.next() {
        if line.trim() != head {
            continue;
        }
        let body: Vec<&str> =
            lines.by_ref().map(str::trim).take_while(|l| !l.starts_with('}')).collect();
        out.push(body.join(" "));
    }
    out
}

fn strip_comments(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find("/*") {
        out.push_str(&rest[..at]);
        rest = rest[at..].find("*/").map_or("", |end| &rest[at + end + 2..]);
    }
    out.push_str(rest);
    out
}

/// `s` split at its commas outside parentheses.
fn split_top(s: &str) -> Vec<&str> {
    let (mut out, mut depth, mut from) = (Vec::new(), 0, 0);
    for (i, ch) in s.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                out.push(s[from..i].trim());
                from = i + 1;
            }
            _ => {}
        }
    }
    out.push(s[from..].trim());
    out
}

/// A CSS length in pixels: `0`, `1px`, `-0.5px`.
fn length(word: &str) -> Option<f32> {
    word.strip_suffix("px").unwrap_or(word).parse().ok()
}

/// `[inset] x y [blur [spread]] colour`, comma-separated; the colour `oklch(..)` or `rgb(..)`.
fn shadows(value: &str) -> Option<Vec<BoxShadow>> {
    split_top(value)
        .into_iter()
        .map(|one| {
            let at = one.find("oklch(").or_else(|| one.find("rgb("))?;
            let color = css_colour(one[at..].trim())?;
            let mut words = one[..at].split_whitespace().peekable();
            let inset = words.next_if_eq(&"inset").is_some();
            let n = words.map(length).collect::<Option<Vec<f32>>>()?;
            let n = |i: usize| px(n.get(i).copied().unwrap_or(0.));
            Some(BoxShadow {
                color,
                offset: point(n(0), n(1)),
                blur_radius: n(2),
                spread_radius: n(3),
                inset,
            })
        })
        .collect()
}

/// `oklch(..)` as `theme::color` reads it, or `rgb(R G B / A)` with 0..255 channels.
fn css_colour(value: &str) -> Option<Hsla> {
    let Some(inner) = value.strip_prefix("rgb(").and_then(|v| v.strip_suffix(')')) else {
        return theme::literal_color(value);
    };
    let (rgb, a) = inner.split_once('/').unwrap_or((inner, "1"));
    let mut channels = rgb.split_whitespace().map(|c| c.parse::<f32>().ok().map(|c| c / 255.));
    let (r, g, b) = (channels.next()??, channels.next()??, channels.next()??);
    Some(Rgba { r, g, b, a: a.trim().parse().ok()? }.into())
}

/// `linear-gradient(Ndeg, oklch(..) P%, ..)`: the angle and the stops, positions 0..1.
fn gradient(value: &str) -> Option<(f32, Vec<(Hsla, f32)>)> {
    let inner = value.strip_prefix("linear-gradient(")?.strip_suffix(')')?;
    let mut parts = split_top(inner).into_iter();
    let angle = parts.next()?.strip_suffix("deg")?.trim().parse().ok()?;
    let stops = parts
        .map(|stop| {
            let end = stop.rfind(')')?;
            let color = theme::literal_color(&stop[..=end])?;
            let at = stop[end + 1..].trim().strip_suffix('%')?.parse::<f32>().ok()?;
            Some((color, at / 100.))
        })
        .collect::<Option<Vec<_>>>()?;
    Some((angle, stops))
}

// --- The windows ----------------------------------------------------------------------------------

/// Which of the app's windows: the main one is opaque unless glass is on and follows the frame's
/// corners; the mini player is made see-through and paints its own rounded card.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Main,
    Mini,
}

/// What a window was last given. The default is the state both are made in: no glass, the
/// appearance the system's, the corners AppKit's.
/// Only AppKit reads past `on` (`mac::apply`).
#[derive(Clone, Copy, PartialEq, Default, Debug)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
struct Applied {
    on: bool,
    /// The appearance held while on: dark, light, or None to follow the system.
    dark: Option<bool>,
    corner: Corner,
}

/// How the window's content is cut.
#[derive(Clone, Copy, PartialEq, Default, Debug)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
enum Corner {
    /// Left to AppKit (glass off).
    #[default]
    Frame,
    /// The frame's own rounded corners, cut into the see-through content.
    Rounded,
    /// Square: fullscreen (theater mode).
    Square,
    /// The mini player's card, at this radius in points.
    Card(f32),
}

/// The windows glass is kept on: each with its kind, what it was given, and whether its kit root
/// surface was given the same (that surface is made after the window's build).
#[derive(Default)]
struct Windows(Vec<(AnyWindowHandle, Kind, Applied, bool)>);

impl Global for Windows {}

/// Keep `window` on glass while the theme is on, from now on. From the window's build, before its
/// first frame. Nothing on a machine that can't show glass.
pub fn adopt(kind: Kind, window: &mut Window, cx: &mut App) {
    if !supported() {
        return;
    }
    let handle = window.window_handle();
    let list = &mut cx.default_global::<Windows>().0;
    list.retain(|(h, ..)| *h != handle);
    list.push((handle, kind, Applied::default(), false));
    put(window, cx);
    // Once the build has made the kit's root, which paints the window's colour under everything.
    cx.defer(move |cx| {
        let _ = handle.update(cx, |_, window, cx| put(window, cx));
    });
}

/// The main window's corners follow it into and out of fullscreen, where the frame is square.
/// Lives as long as `cx`'s entity.
pub fn watch<T: 'static>(window: &mut Window, cx: &mut Context<T>) {
    if !supported() {
        return;
    }
    cx.observe_window_bounds(window, |_, window, cx| put(window, cx)).detach();
}

/// Every adopted window to the theme now applied: after `theme::apply`, which runs inside a
/// window's own update, so the windows are updated once it is done.
pub(crate) fn sync(cx: &mut App) {
    if !supported() {
        return;
    }
    cx.defer(|cx| {
        let handles: Vec<AnyWindowHandle> =
            cx.default_global::<Windows>().0.iter().map(|(h, ..)| *h).collect();
        for handle in handles {
            if handle.update(cx, |_, window, cx| put(window, cx)).is_err() {
                // Closed: the mini player and the main window are made again, not reopened.
                cx.default_global::<Windows>().0.retain(|(h, ..)| *h != handle);
            }
        }
    });
}

/// `window` given what the theme and the mode want now, when that changed.
fn put(window: &mut Window, cx: &mut App) {
    let handle = window.window_handle();
    let Some(&(_, kind, was, rooted)) =
        cx.default_global::<Windows>().0.iter().find(|(h, ..)| *h == handle)
    else {
        return;
    };
    let now = want(kind, window, cx);
    let root = window.root::<gpui_component::Root>().flatten();
    let restyle = root.is_some() && (!rooted || now.on != was.on);
    if now == was && !restyle {
        return;
    }
    if kind == Kind::Main && now.on != was.on {
        // GPUI's own switch: the window non-opaque and its Metal layer clear, or back.
        window.set_background_appearance(if now.on {
            gpui::WindowBackgroundAppearance::Transparent
        } else {
            gpui::WindowBackgroundAppearance::Opaque
        });
    }
    #[cfg(target_os = "macos")]
    mac::apply(window, was, now);
    // The kit's root surface paints the theme's background under the whole window: clear on
    // glass, the kit's own again off it (an unset fill falls back to its default).
    if let Some(root) = root.filter(|_| restyle) {
        root.update(cx, |root, cx| {
            root.style().background = now.on.then(|| Hsla::transparent_black().into());
            cx.notify();
        });
    }
    let rooted = rooted && now.on == was.on || restyle;
    if let Some(entry) = cx.default_global::<Windows>().0.iter_mut().find(|(h, ..)| *h == handle) {
        (entry.2, entry.3) = (now, rooted);
    }
}

fn want(kind: Kind, window: &Window, cx: &App) -> Applied {
    if look(cx).is_none() {
        return Applied::default();
    }
    let mode = super::super::nav::state(cx).db.get_setting(theme::MODE_KEY);
    Applied { on: true, dark: forced(mode.as_deref()), corner: corner(kind, window) }
}

/// The appearance glass is held to for the `native_mode` setting: what the app draws in, or None
/// while it follows the system, as the glass does. Unset is dark, as `theme::is_dark` reads it.
pub(super) fn forced(mode: Option<&str>) -> Option<bool> {
    match mode {
        Some("light") => Some(false),
        Some("system") => None,
        _ => Some(true),
    }
}

fn corner(kind: Kind, window: &Window) -> Corner {
    match kind {
        Kind::Main if window.is_fullscreen() => Corner::Square,
        Kind::Main => Corner::Rounded,
        // The card's `radius_2xl`, in the window's points.
        Kind::Mini => Corner::Card(f32::from(theme::radius_2xl()) * window.zoom()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_glass_falls_back_where_it_cannot_be_shown() {
        let db = Db::open(std::path::Path::new(":memory:")).unwrap();
        db.set_setting(theme::THEME_KEY, ID);
        // Where it can be shown, it stays.
        assert_eq!(preset_on(&db, true), ID);
        assert_eq!(db.get_setting(theme::THEME_KEY).as_deref(), Some(ID));
        // Where it can't (a backup restored on an older Mac), Default, and saved so.
        assert_eq!(preset_on(&db, false), "default");
        assert_eq!(db.get_setting(theme::THEME_KEY).as_deref(), Some("default"));
        // Any other preset is left as it is.
        db.set_setting(theme::THEME_KEY, "neon");
        assert_eq!(preset_on(&db, false), "neon");
        db.delete_setting(theme::THEME_KEY);
        assert_eq!(preset_on(&db, false), "default");
        assert_eq!(db.get_setting(theme::THEME_KEY), None);
    }

    #[test]
    fn the_picker_offers_glass_only_where_it_shows() {
        assert_eq!(offered(ID), supported());
        for (id, _) in theme::PRESETS.iter().filter(|(id, _)| *id != ID) {
            assert!(offered(id), "{id}");
        }
        // This machine's answer, the one `apply_saved` acts on.
        let db = Db::open(std::path::Path::new(":memory:")).unwrap();
        db.set_setting(theme::THEME_KEY, ID);
        let want = if supported() { ID } else { "default" };
        assert_eq!(saved_preset(&db), want);
    }

    #[test]
    fn glass_fills_read_out_of_the_theme() {
        for dark in [false, true] {
            let g = Look::read(dark).unwrap_or_else(|| panic!("dark {dark}"));
            assert!(g.fill.a > 0. && g.fill.a < 1., "{:?}", g.fill);
            assert!(g.page.a > 0. && g.page.a < 1.);
            assert_eq!(g.sheen.0, 160.);
            assert_eq!(g.sheen.1.len(), 4);
            assert!((g.sheen.1[1].1 - 0.38).abs() < 1e-6);
            assert_eq!(g.rim.len(), 3);
            assert!(g.rim.iter().all(|s| s.inset));
            assert_eq!(g.rim[1].offset.y, px(1.));
            assert_eq!(g.drop.len(), 2);
            assert!(g.drop.iter().all(|s| !s.inset));
            assert_eq!((g.drop[0].blur_radius, g.drop[0].spread_radius), (px(30.), px(-8.)));
        }
        // Dark reads its own block over the light one.
        assert_ne!(Look::read(false).unwrap().fill, Look::read(true).unwrap().fill);
    }

    #[test]
    fn source_over_compositing() {
        let white = |a: f32| Hsla { h: 0., s: 0., l: 1., a };
        let c = over(white(0.5), white(0.38));
        assert!((c.a - 0.69).abs() < 1e-4 && c.l > 0.99, "{c:?}");
        let on_black = over(gpui::black(), white(0.5));
        assert!((on_black.a - 1.).abs() < 1e-6 && (on_black.l - 0.5).abs() < 0.01);
        assert_eq!(over(Hsla::transparent_black(), Hsla::transparent_black()).a, 0.);
    }

    #[test]
    fn the_glass_follows_a_forced_mode_only() {
        assert_eq!(forced(Some("light")), Some(false));
        assert_eq!(forced(Some("dark")), Some(true));
        assert_eq!(forced(None), Some(true));
        assert_eq!(forced(Some("system")), None);
    }
}
