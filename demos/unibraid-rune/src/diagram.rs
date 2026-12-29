use crate::{device_art::device, ui::*};
use rune::{El, LineCap, Shape, StrokeStyle, canvas, col, el, row};
fn curve(w: f32, y: f32, offset: f32) -> String {
    let a = w * 0.25;
    let b = w * 0.75;
    let s = w * 0.12;
    let u = y + offset;
    format!(
        "M0 {y} C{s} {y} {s} {u} {a} {u} H{b} C{} {u} {} {y} {w} {y}",
        w - s,
        w - s
    )
}
fn wires(w: f32, h: f32, y: f32, dist: f32, paths: usize) -> El {
    let mut lines = Shape::new();
    if paths > 0 {
        let main = curve(w, y, -dist);
        let alt = curve(w, y, dist);
        lines = lines
            .stroke_svg(&main, 8., LineCap::Round, c(BLUE).alpha(0.07))
            .stroke_svg(&main, 2.4, LineCap::Round, c(BLUE));
        if paths > 1 {
            lines = lines.stroke_svg_styled(
                &alt,
                1.8,
                &StrokeStyle::default()
                    .with_cap(LineCap::Round)
                    .with_dash_array([5., 5.]),
                c(0x37a999),
            );
        }
    } else {
        lines = lines.stroke_svg_styled(
            &curve(w, y, 0.),
            1.6,
            &StrokeStyle::default().with_dash_array([5., 6.]),
            c(0x98a6ba),
        );
    }
    for x in [5., w - 5.] {
        let ink = if paths > 0 { BLUE } else { MUTED };
        lines = lines
            .rounded_rect([x - 5., y - 5., 10., 10.], 5., c(ink))
            .rounded_rect([x - 2.5, y - 2.5, 5., 5.], 2.5, c(WHITE));
    }
    canvas(lines.view_box(w, h)).size(w, h)
}
pub struct Endpoint<'a> {
    pub kind: &'a str,
    pub name: &'a str,
    pub label: &'a str,
}

/// Draw a line only when this route is actually available.
pub fn network(
    w: f32,
    local: Endpoint,
    remote: Endpoint,
    paths: usize,
    label: &str,
    control: El,
    badge: impl Fn(usize, bool) -> El,
) -> El {
    let small = w < 565.;
    let h = if small { 198. } else { 234. };
    let y = if small { 102. } else { 116. };
    let dist = if paths < 2 {
        0.
    } else if small {
        22.
    } else {
        27.
    };
    let size = (w * 0.235).clamp(56., 152.);
    let center = (w * 0.198).min(175.);
    let offset = center + size * 0.455;
    let width = w - 2. * offset;
    let compact = width < 215.;
    let mut grid = Shape::new();
    for j in 0..(h as i32 / 16) {
        for i in 0..(w as i32 / 16) {
            let x = (i * 16 + 10) as f32;
            let y = (j * 16 + 10) as f32;
            grid = grid.rounded_rect([x, y, 1.6, 1.6], 0.8, c(0x93acda).alpha(0.33));
        }
    }
    let mut sheet = el()
        .key("diagram")
        .size(w, h)
        .radius(18.)
        .border(1., c(0xe0e8fa))
        .gradient(c(0xf5f9ff), c(0xecf2ff))
        .child(canvas(grid.view_box(w, h)).size(w, h).absolute(0., 0.))
        .child(wires(width, h, y, dist, paths).absolute(offset, 0.));
    for (cx, endpoint) in [(center, local), (w - center, remote)] {
        let bw = 2. * center - 4.;
        sheet = sheet
            .child(device(endpoint.kind, size).absolute(cx - size / 2., y - size * 0.338))
            .child(
                col()
                    .w(bw)
                    .items_center()
                    .gap(3.)
                    .absolute(cx - bw / 2., y + size * 0.356 + 10.)
                    .child(t(endpoint.name, if small { 11. } else { 14. }, 610., INK).truncate())
                    .child(t(endpoint.label, 12., 460., SECOND).truncate()),
            );
    }
    let top = row()
        .w(w - 28.)
        .absolute(14., 10.)
        .center_y()
        .gap(6.)
        .child(glyph("paths", 16., SECOND))
        .child(t(label, 12.5, 510., SECOND))
        .child(gap())
        .child(control);
    for j in 0..paths.max(1) {
        let shift = if j == 0 { -dist } else { dist };
        sheet = sheet.child(
            row()
                .key(format!("wire-{j}"))
                .absolute(offset, y + shift - 14.5)
                .w(width)
                .justify_center()
                .child(badge(j, compact)),
        );
    }
    sheet.child(top)
}
