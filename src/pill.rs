//! The pill: hearit's one piece of visible UI, allowed by the north star
//! because a thing that makes sound owes you its off switch. The dot-matrix
//! grid is content, not decoration — speak.rs runs an FFT over the samples
//! actually leaving for the speaker and sends 32 band heights ~30 times a
//! second; this file only draws them.
//!
//! A dark-only overlay with one temperature of dark: the surface is the
//! matrix's own background colour, so its palette sits in the surface it was
//! tuned against. No translucency either: letting whatever is behind the
//! pill play with the matrix's details was busier than a solid pane.

use crate::coordinator::Event;
use crate::App;
use rune::{
    col, el, icon, row, Color, Cursor, Cx, Display, El, Icon, OverlayHandle, OverlayPlacement,
    OverlaySpec, Shadow, Spring,
};
use std::sync::mpsc::Sender;

pub const BANDS: usize = 32;
pub const ROWS: u8 = 6;
/// How many cells each band lights, from the bottom.
pub type Heights = [u8; BANDS];

const WIDTH: f32 = 380.0;
const HEIGHT: f32 = 80.0;
/// Physical pixels between the pill and the bottom of the screen.
const BOTTOM_GAP: f64 = 96.0;

const PAD: f32 = 12.0;
const GAP: f32 = 3.0;
const CELL_RADIUS: f32 = 2.0;
/// Concentric with the cells in its corners, so it can't drift from them.
const RADIUS: f32 = PAD + CELL_RADIUS;
const STOP_WIDTH: f32 = 44.0;
/// Square cells that fill what the pads, the divider and the stop leave.
const CELL: f32 =
    (WIDTH - PAD - (PAD + 1.0) - STOP_WIDTH - GAP * (BANDS - 1) as f32) / BANDS as f32;

const SURFACE: u32 = 0x10151a;
const OFF: u32 = 0x1b2229;
const BODY: u32 = 0x38944c;
/// The topmost lit cell is lighter.
const CAP: u32 = 0x50be62;
/// The pale middle of a lit cell: white at 42%, over the surface.
const HEART: u32 = 0x74777a;

pub struct Pill {
    heights: Heights,
    events: Sender<Event>,
}

/// Add the pill to the app, hidden. It must NEVER take focus, or the app
/// the user is reading loses its selection. RUNE's overlays don't, by
/// default; a click on the pill still lands on the pill.
pub fn attach<S: 'static>(host: &mut rune::App<S>, events: Sender<Event>) -> OverlayHandle<Pill> {
    let spec = OverlaySpec::new("hearit", (WIDTH, HEIGHT), view).interactive(true);
    let pill = Pill {
        heights: [0; BANDS],
        events,
    };
    host.overlay(spec, pill)
}

pub fn show(app: &App, visible: bool) {
    if !visible {
        app.pill.hide();
        return;
    }
    // Asked every time: the primary display may have changed.
    if let Some(primary) = rune::displays().iter().find(|display| display.primary) {
        app.pill.set_placement(Some(bottom_center(primary)));
    }
    app.pill.show();
}

pub fn draw(app: &App, heights: Heights) {
    app.pill.update_if(move |pill, _| {
        let changed = pill.heights != heights;
        pill.heights = heights;
        changed
    });
}

fn bottom_center(display: &Display) -> OverlayPlacement {
    let (width, height) = display.size;
    let [x, y] = place(width, height, display.scale);
    OverlayPlacement::Rect {
        x,
        y,
        width: WIDTH,
        height: HEIGHT,
    }
}

/// The pill's top-left, in points, on a screen given in physical pixels.
fn place(width: u32, height: u32, scale: f64) -> [f32; 2] {
    let x = (f64::from(width) / scale - f64::from(WIDTH)) / 2.0;
    let y = (f64::from(height) - BOTTOM_GAP) / scale - f64::from(HEIGHT);
    [x.max(0.0) as f32, y.max(0.0) as f32]
}

// ---- drawing -----------------------------------------------------------

static CROSS: Icon = Icon {
    name: "x-mark",
    view: 16.0,
    body: r#"<path fill="currentColor" d="M5.28 4.22a.75.75 0 0 0-1.06 1.06L6.94 8l-2.72 2.72a.75.75 0 1 0 1.06 1.06L8 9.06l2.72 2.72a.75.75 0 1 0 1.06-1.06L9.06 8l2.72-2.72a.75.75 0 0 0-1.06-1.06L8 6.94 5.28 4.22Z"/>"#,
};

fn view(pill: &Pill, _: &mut Cx<Pill>) -> El {
    row()
        .key("pill")
        .size(WIDTH, HEIGHT)
        .pl(PAD)
        .items_center()
        .fill(Color::srgb(SURFACE))
        .radius(RADIUS)
        .clip_rounded(RADIUS)
        // The matrix is a meter: it moves in steps, never in springs.
        .instant_changes()
        .motion(Spring::NONE)
        .child(spectrum(&pill.heights))
        .child(divider())
        .child(stop_button())
        .child(ring())
}

fn spectrum(heights: &Heights) -> El {
    row()
        .key("spectrum")
        .role("img")
        .label("voice spectrum")
        .clip_rounded(0.0)
        .gap(GAP)
        .children(heights.iter().map(|&height| {
            col()
                .gap(GAP)
                .children((1..=ROWS).rev().map(|row| cell(row, height)))
        }))
}

/// `row` counts from the bottom, starting at 1.
fn cell(row: u8, height: u8) -> El {
    let cell = el().size(CELL, CELL).radius(CELL_RADIUS);
    if row > height {
        return cell.fill(Color::srgb(OFF));
    }
    // A frosted emitter: a pale heart, and a soft glow around it.
    let color = Color::srgb(if row == height { CAP } else { BODY });
    let to_far_corner = CELL * f32::hypot(0.5, 0.58);
    cell.radial_gradient(
        [0.5, 0.42],
        to_far_corner,
        [(0.0, Color::srgb(HEART)), (0.62, color)],
    )
    .box_shadow(Shadow {
        blur: 8.0,
        color: color.alpha(0.67),
        ..Shadow::default()
    })
}

fn divider() -> El {
    el().size(1.0, HEIGHT - 20.0)
        .ml(PAD)
        .fill(Color::WHITE.alpha(0.08))
}

/// The off switch, as structure instead of ornament: a full-height end cap,
/// the pill's third column. Dormant like an unlit cell; it wakes on hover.
fn stop_button() -> El {
    el().key("stop")
        .role("button")
        .label("Stop speaking")
        .hover_group()
        .size(STOP_WIDTH, HEIGHT)
        .center()
        .cursor(Cursor::Pointer)
        .hover_fill(Color::WHITE.alpha(0.05))
        .press_fill(Color::WHITE.alpha(0.09))
        .focus_ring(2.0, -4.0, Color::srgb(CAP))
        .on_press(|pill: &mut Pill| {
            let _ = pill.events.send(Event::StopClicked);
        })
        .child(
            icon(&CROSS, 16.0)
                .color(Color::srgb(0x8b949e))
                .group_color(Color::srgb(0xe6edf3)),
        )
}

/// The hairline edge, laid over everything so the stop's hover can't cover
/// it.
fn ring() -> El {
    el().absolute(0.0, 0.0)
        .size(WIDTH, HEIGHT)
        .radius(RADIUS)
        .border(1.0, Color::WHITE.alpha(0.06))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sits_at_the_bottom_centre_at_any_scale() {
        assert_eq!(place(1920, 1080, 1.0), [770.0, 904.0]);
        // 150%: 96 physical pixels are 64 points.
        assert_eq!(place(2880, 1620, 1.5), [770.0, 936.0]);
        assert_eq!(place(200, 100, 1.0), [0.0, 0.0]);
    }

    #[test]
    fn the_grid_fits_between_the_pads() {
        let grid = CELL * f32::from(ROWS) + GAP * f32::from(ROWS - 1);
        assert!((HEIGHT - grid) / 2.0 >= PAD);
    }
}
