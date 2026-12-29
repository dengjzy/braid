use crate::model::*;
use rune::{Color, Cursor, El, LineCap, Shape, TextStyle, Tx, canvas, col, el, row, text};

pub const INK: u32 = 0x182338;
pub const SECOND: u32 = 0x566680;
pub const MUTED: u32 = 0x66768d;
pub const BLUE: u32 = 0x305fea;
pub const TEAL: u32 = 0x078576;
pub const ORANGE: u32 = 0xb35a0e;
pub const LIGHT: u32 = 0xf5f7fb;
pub const LINE: u32 = 0xe5eaf2;
pub const WHITE: u32 = 0xffffff;
pub const GREEN: u32 = 0x149b6a;
pub const PALE: u32 = 0xeaf0ff;
pub const BAD: u32 = 0xc43e4d;
pub fn c(n: u32) -> Color {
    Color::srgb(n)
}
pub fn t(content: impl Into<String>, sz: f32, weight: f32, color: u32) -> El {
    text(content.into())
        .font(TextStyle::new(sz, weight))
        .color(c(color))
        .nowrap()
}
pub fn para(s: impl Into<String>) -> El {
    text(s.into())
        .w_full()
        .wrap()
        .font(TextStyle::new(14., 420.).lh(23.))
        .color(c(SECOND))
}
pub fn gap() -> El {
    el().grow(1.).shrink()
}
pub fn rule() -> El {
    el().w_full().h(1.).fill(c(LINE))
}
pub fn dot(color: u32, size: f32) -> El {
    el().size(size, size).radius(size / 2.).fill(c(color))
}
pub fn pill(label: &str, fg: u32, bg: u32) -> El {
    row()
        .h(24.)
        .center()
        .px(9.)
        .radius(7.)
        .fill(c(bg))
        .child(t(label, 12., 550., fg))
}

pub fn brand() -> El {
    let s = Shape::new()
        .stroke_svg(
            "M5 10 V22 C5 35 17 36 23 24 L31 8",
            6.,
            LineCap::Round,
            c(BLUE),
        )
        .stroke_svg(
            "M35 30 V18 C35 5 23 4 17 16 L9 32",
            6.,
            LineCap::Round,
            c(0x17b8bd),
        )
        .stroke_svg(
            "M11 32 C16 34 21 29 23 24 L27 16",
            6.,
            LineCap::Round,
            c(BLUE),
        );
    canvas(s.view_box(40., 40.)).size(39., 39.)
}

pub fn glyph(name: &str, sz: f32, color: u32) -> El {
    let path = match name {
        "monitor" | "dell" => {
            "M5 4H19Q21 4 21 6V15Q21 17 19 17H5Q3 17 3 15V6Q3 4 5 4 M12 17V21M8 21H16"
        }
        "mac" => "M4 16V6Q4 4 6 4H18Q20 4 20 6V16 M2 17H22L21 19Q21 20 19 20H5Q3 20 3 19Z",
        "phone" => "M8 2H16Q18 2 18 4V20Q18 22 16 22H8Q6 22 6 20V4Q6 2 8 2 M11 19H13",
        "ubuntu" => {
            "M5 3H19Q21 3 21 5V8Q21 10 19 10H5Q3 10 3 8V5Q3 3 5 3 M5 14H19Q21 14 21 16V19Q21 21 19 21H5Q3 21 3 19V16Q3 14 5 14 M7 6.5h1M7 17.5h1"
        }
        "copy" => {
            "M14 9H19Q21 9 21 11V19Q21 21 19 21H11Q9 21 9 19V11Q9 9 11 9Z M15 6V5Q15 3 13 3H5Q3 3 3 5V13Q3 15 5 15H6"
        }
        "plus" => "M5 12H19M12 5V19",
        "x" => "M6 6L18 18M6 18L18 6",
        "back" => "M15 5L8 12L15 19",
        "next" => "M9 5L16 12L9 19",
        "check" => "M4 12L9 17L20 6",
        "alert" => "M12 3L22 20H2Z M12 9V13M12 16.5V16.6",
        "pulse" => "M2 12H7L10 4L14 20L17 12H22",
        "arrow" => "M3 12H21 M14 5L21 12L14 19",
        "link" => {
            "M10 13.5Q11.8 16 15 13.5L20 8.5A4 4 0 0 0 14.5 3L11.5 6 M14 10.5Q12.2 8 9 10.5L4 15.5A4 4 0 0 0 9.5 21L12.5 18"
        }
        "shield" => "M12 2L20 5V11Q20 18 12 22Q4 18 4 11V5Z M8.5 11L11 13.5L16 8.5",
        "settings" => {
            "M3 7H8M12 7H21 M3 17H13 M17 17H21 M8 7A2 2 0 1 0 12 7A2 2 0 1 0 8 7 M13 17A2 2 0 1 0 17 17A2 2 0 1 0 13 17"
        }
        "search" => "M17 10.5A6.5 6.5 0 1 0 4 10.5A6.5 6.5 0 1 0 17 10.5 M15.2 15.2L21 21",
        "reset" => "M3 11A9 9 0 1 1 5 18M3 5V11H9",
        "record" => "M12 3A9 9 0 1 0 21 12A9 9 0 0 0 12 3 M12 7V12L15 14",
        "switch" => "M3 8H21L16 3 M21 16H3L8 21",
        "paths" => "M3 5H7C13 5 11 19 17 19H21L18 16M3 19H7C13 19 11 5 17 5H21L18 8",
        "end" => "M4 7V4H8M16 4H20V7 M4 17V20H8 M16 20H20V17 M7 12H17",
        "lock" => "M6 10H18V21H6Z M8 10V7A4 4 0 0 1 16 7V10 M12 14V17",
        _ => "M12 3A9 9 0 1 0 21 12A9 9 0 0 0 12 3 M12 11V16M12 7.5V7.6",
    };
    canvas(
        Shape::new()
            .stroke_svg(path, 1.85, LineCap::Round, c(color))
            .view_box(24., 24.),
    )
    .size(sz, sz)
}
pub fn emblem(i: usize) -> El {
    let ink = [BLUE, 0xe97921, 0x344054, 0xe49c08][i];
    let bg = [0xeaf1ff, 0xfff3e9, 0xeff2f6, 0xfff6d9][i];
    let mut s = Shape::new();
    if i == 2 {
        for y in 0..3 {
            for x in 0..3 {
                s = s.rounded_rect(
                    [2. + x as f32 * 7.2, 2. + y as f32 * 7.2, 5., 5.],
                    2.5,
                    c(ink).alpha(if y == 1 || x == 1 && y == 2 { 1. } else { 0.32 }),
                );
            }
        }
    } else if i == 1 {
        s = s
            .fill_svg("M1 12L7 4L19 2L15 8L23 7L15 15L7 14L11 20L5 17Z", c(ink))
            .fill_svg("M7 11L17 6L12 11Z", c(WHITE));
    } else if i == 3 {
        s = s.stroke_svg(
            "M4 9L12 4L20 9V16L12 21L4 16Z M4 9L12 14L20 9 M12 14V21",
            2.,
            LineCap::Round,
            c(ink),
        );
    } else {
        s = s.stroke_svg("M3 8H20L15 3M21 16H4L9 21", 2.3, LineCap::Round, c(ink));
    }
    el().size(34., 34.)
        .radius(10.)
        .fill(c(bg))
        .center()
        .child(canvas(s.view_box(24., 24.)).size(21., 21.))
}

pub fn clickable(e: El, id: &str, name: &str) -> El {
    e.key(id.to_string())
        .role("button")
        .label(name.to_string())
        .cursor(Cursor::Pointer)
        .focusable(true)
        .focus_ring(2., 1., c(BLUE))
        .hover(c(0x5578bc).alpha(0.08))
        .press(c(INK).alpha(0.09))
}
pub fn action(
    id: &str,
    label: &str,
    ico: &str,
    primary: bool,
    go: impl Fn(&mut State) + 'static,
) -> El {
    let ink = if primary { WHITE } else { INK };
    let mut b = row().h(39.).radius(10.).gap(8.).px(15.).center();
    if primary {
        b = b.fill(c(BLUE)).shadow(2., 4., c(BLUE).alpha(0.16));
    } else {
        b = b.fill(c(WHITE)).border(1., c(0xdce2ed));
    }
    if !ico.is_empty() {
        b = b.child(glyph(ico, 17., ink));
    }
    b = b.child(t(label, 14., 560., ink));
    clickable(b, id, label).on_press(move |s: &mut State| go(s))
}
pub fn bare(id: &str, ico: &str, label: &str, ink: u32, go: impl Fn(&mut State) + 'static) -> El {
    let mut e = row().center().gap(6.).radius(7.).px(7.).h(32.);
    if !ico.is_empty() {
        e = e.child(glyph(ico, 16., ink));
    }
    clickable(e.child(t(label, 13., 510., ink)), id, label).on_press(move |s: &mut State| go(s))
}
pub fn copy_address(ip: &str, copied: bool) -> El {
    let ip = ip.to_owned();
    let label = if copied { "已复制" } else { "复制 IP" };
    let button = row()
        .h(39.)
        .radius(10.)
        .px(15.)
        .gap(8.)
        .center()
        .fill(c(WHITE))
        .border(1., c(0xdce2ed))
        .child(glyph(
            if copied { "check" } else { "copy" },
            16.,
            if copied { TEAL } else { SECOND },
        ))
        .child(t(label, 14., 560., INK));
    clickable(button, "copy-ip", label).on_press(move |s: &mut State, tx: &mut Tx| {
        tx.copy(&ip);
        s.copied = true;
    })
}
pub fn copy(id: &str, data: &str, copied: bool) -> El {
    let data = data.to_owned();
    clickable(
        row()
            .center()
            .gap(6.)
            .radius(6.)
            .h(26.)
            .px(4.)
            .child(t(&data, 13., 490., SECOND))
            .child(glyph(
                if copied { "check" } else { "copy" },
                15.,
                if copied { TEAL } else { MUTED },
            )),
        id,
        "复制地址或演示码",
    )
    .on_press(move |s: &mut State, tx: &mut Tx| {
        tx.copy(&data);
        s.copied = true;
    })
}
pub fn scroll(key: &str) -> El {
    col()
        .key(key.to_string())
        .w_full()
        .grow(1.)
        .shrink()
        .scroll(rune::ScrollSpec {
            stick_bottom: false,
        })
}
