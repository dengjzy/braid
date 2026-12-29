//! Screen art, cases and shadows share a 152 by 108 point coordinate system.
use rune::{Color, El, Shape, ShapeGradient as Gradient, canvas};

pub fn device(kind: &str, width: f32) -> El {
    let shape = match kind {
        "mac" => laptop(),
        "phone" => phone(),
        "ubuntu" => monitor(true),
        _ => monitor(false),
    };
    canvas(shape.view_box(152.0, 108.0)).size(width, width * 108.0 / 152.0)
}

fn c(rgb: u32) -> Color {
    Color::srgb(rgb)
}

fn ramp<const N: usize>(start: [f32; 2], end: [f32; 2], stops: [(f32, u32); N]) -> Gradient {
    Gradient::linear(start, end, stops.map(|(t, rgb)| (t, c(rgb))))
}

fn vertical(top: u32, bottom: u32) -> Gradient {
    Gradient::vertical(c(top), c(bottom))
}

fn shadow(y: f32, rx: f32) -> Shape {
    let mut s = Shape::new();
    for (r, h, alpha) in [(rx, 8.0, 0.19), (rx * 0.79, 3.0, 0.31)] {
        let ink = c(0x263c66);
        s = s.rect_gradient(
            [76.0 - r, y - h, r * 2.0, h * 2.0],
            Gradient::radial(
                [76.0, y],
                [r, h],
                [(0.0, ink.alpha(alpha)), (1.0, ink.alpha(0.0))],
            ),
        );
    }
    s
}

fn monitor(ubuntu: bool) -> Shape {
    let s = shadow(97.0, 53.0)
        .rounded_rect_gradient([49.0, 95.0, 54.0, 3.0], 1.3, vertical(0xa2afc2, 0x65748a))
        .fill_svg_gradient(
            "M49 96 L55 91 Q56 90 58 90 H94 Q96 90 97 91 L103 96 Z",
            ramp(
                [49.0, 96.0],
                [103.0, 96.0],
                [(0.0, 0xe2e9f2), (0.5, 0xa0adbe), (1.0, 0xf5f8fd)],
            ),
        )
        .fill_svg_gradient(
            "M66 79 H86 V89 Q86 92 91 94 H61 Q66 92 66 89 Z",
            ramp(
                [76.0, 82.0],
                [76.0, 94.0],
                [(0.0, 0x5b677b), (0.45, 0x9aa8ba), (1.0, 0xdfe6ee)],
            ),
        )
        .rounded_rect_gradient([10.0, 7.0, 132.0, 76.0], 4.0, vertical(0x9aa9ba, 0x546070))
        .rounded_rect_gradient([10.6, 7.7, 130.8, 74.5], 3.5, vertical(0x252f40, 0x101722));
    let screen = [13.4, 10.6, 125.2, 67.8];
    if ubuntu {
        s.rounded_rect_gradient(
            screen, 1.0,
            ramp([28.0, 14.0], [132.0, 74.0], [(0.0, 0xffad56), (0.4, 0xf95e2b), (1.0, 0xc32655)]),
        )
        .fill_svg_gradient(
            "M13.4 30 Q73 18 93 78.4 H14.4 Q13.4 78.4 13.4 77.4 Z",
            vertical(0xff754d, 0xe4333f),
        )
        .fill_svg_gradient(
            "M13.4 67 C83 83 82 5 138.6 18 V77.4 Q138.6 78.4 137.6 78.4 H14.4 Q13.4 78.4 13.4 77.4 Z",
            ramp([112.0, 16.0], [93.0, 78.0], [(0.0, 0xff9971), (0.3, 0xdb3057), (1.0, 0x572061)]),
        )
        .fill_svg_gradient("M47 78.4 C88 72 100 31 138.6 33 V62 C120 61 101 70 92 78.4 Z", vertical(0xfa4660, 0x8e1952))
    } else {
        // Sweep successive folds from icy highlights down into the blue foreground.
        s.rounded_rect_gradient(
            screen, 1.0,
            ramp([22.0, 6.0], [113.0, 70.0], [(0.0, 0x66b8ff), (0.46, 0xd3f5ff), (1.0, 0x68c7fd)]),
        )
        .fill_svg_gradient(
            "M13.4 21 C45 26 48 66 96 48 Q120 38 138.6 41 V72 H13.4 Z",
            vertical(0xb7f8ff, 0x1d83f5),
        )
        .fill_svg_gradient(
            "M13.4 58 C83 70 64 12 138.6 20 V72 H13.4 Z",
            ramp([105.0, 17.0], [112.0, 69.0], [(0.0, 0x75ebff), (0.26, 0x309eff), (0.7, 0x125bf3), (1.0, 0x1334bc)]),
        )
        .fill_svg_gradient(
            "M13.4 37 C67 22 74 85 138.6 36 V77.4 Q138.6 78.4 137.6 78.4 H14.4 Q13.4 78.4 13.4 77.4 Z",
            ramp([16.0, 50.0], [139.0, 55.0], [(0.0, 0x2183ff), (0.35, 0x1647d8), (0.65, 0x72dfff), (1.0, 0x3e7bfb)]),
        )
        .fill_svg_gradient(
            "M13.4 64 C66 91 86 30 138.6 46 V77.4 Q138.6 78.4 137.6 78.4 H14.4 Q13.4 78.4 13.4 77.4 Z",
            ramp([91.0, 39.0], [109.0, 79.0], [(0.0, 0x50ecff), (0.39, 0x247bff), (1.0, 0x1426b4)]),
        )
        .fill_svg_gradient("M31 78.4 C72 74 72 43 122 45 C89 47 92 68 78 78.4 Z", vertical(0x88ebff, 0x273de8))
    }
}

fn laptop() -> Shape {
    shadow(96.0, 75.0)
        .rounded_rect_gradient([17.5, 12.0, 117.0, 78.5], 5.0, vertical(0x8c97aa, 0x576372))
        .rounded_rect_gradient([18.2, 12.7, 115.6, 77.1], 4.4, vertical(0x212536, 0x10121c))
        .rounded_rect_gradient(
            [21.3, 15.7, 109.4, 70.2], 2.0,
            ramp([38.0, 15.7], [117.0, 72.0], [(0.0, 0x7961f2), (0.36, 0xc997ff), (0.64, 0xffc3aa), (1.0, 0xf57571)]),
        )
        .fill_svg_gradient(
            "M21.3 44 C66 61 74 37 86 15.7 H116 C97 31 104 67 64 84 H21.3 Z",
            ramp([70.0, 19.0], [94.0, 70.0], [(0.0, 0xffb8cb), (0.43, 0xff898c), (1.0, 0xd24783)]),
        )
        .fill_svg_gradient(
            "M21.3 23 C54 25 74 78 130.7 46 V83.9 Q130.7 85.9 128.7 85.9 H23.3 Q21.3 85.9 21.3 83.9 Z",
            ramp([32.0, 32.0], [124.0, 69.0], [(0.0, 0xb5b7ff), (0.4, 0x7054ff), (0.7, 0x8447dd), (1.0, 0x43248c)]),
        )
        .fill_svg_gradient(
            "M21.3 70 C65 87 88 33 130.7 39 V54 C102 53 92 75 73 85.9 H23.3 Q21.3 85.9 21.3 83.9 Z",
            ramp([90.0, 36.0], [99.0, 75.0], [(0.0, 0xffbdcc), (0.42, 0xde78f1), (1.0, 0x5d32ca)]),
        )
        .fill_svg_gradient(
            "M21.3 56 C44 54 77 97 130.7 65 V83.9 Q130.7 85.9 128.7 85.9 H23.3 Q21.3 85.9 21.3 83.9 Z",
            ramp([51.0, 60.0], [65.0, 89.0], [(0.0, 0x9073ff), (0.48, 0x442cc3), (1.0, 0x181674)]),
        )
        .rounded_rect([68.5, 14.7, 15.0, 4.0], 1.4, c(0x171a25))
        .rounded_rect([75.4, 16.1, 1.2, 1.2], 0.6, c(0x404c68))
        .fill_svg_gradient("M18 89 H134 L147 92.8 H5 Z", vertical(0x8e9aad, 0xf2f6fc))
        .fill_svg_gradient(
            "M5 92.6 H147 Q146 96.6 138 96.6 H14 Q6 96.6 5 92.6 Z",
            ramp([5.0, 92.6], [5.0, 96.6], [(0.0, 0xe9f1fe), (0.31, 0xb4bfd0), (1.0, 0x748398)]),
        )
        .fill_svg_gradient("M64 92.5 H88 Q87 94.5 85 94.5 H67 Q65 94.5 64 92.5 Z", vertical(0x54637b, 0xb4bfd0))
}

fn phone() -> Shape {
    shadow(99.0, 39.0)
        .rounded_rect([51.0, 30.0, 1.5, 17.0], 0.6, c(0x697389))
        .rounded_rect([99.5, 37.0, 1.5, 11.0], 0.6, c(0x697389))
        .rounded_rect_gradient([51.8, 3.0, 48.4, 96.0], 8.5, vertical(0x9eaabe, 0x526176))
        .rounded_rect([52.6, 3.8, 46.8, 94.4], 8.0, c(0x141925))
        .rounded_rect_gradient(
            [54.7, 5.9, 42.6, 90.2],
            6.0,
            ramp(
                [60.0, 6.0],
                [92.0, 97.0],
                [(0.0, 0x428bfc), (0.41, 0x7af5eb), (1.0, 0x035fb6)],
            ),
        )
        .fill_svg_gradient(
            "M54.7 25 Q88 36 97.3 76 V90 Q64 65 54.7 62 Z",
            vertical(0x94ffe5, 0x147fdc),
        )
        .fill_svg_gradient(
            "M54.7 74 C78 47 62 38 97.3 20 V90.1 Q97.3 96.1 91.3 96.1 H60.7 Q54.7 96.1 54.7 90.1 Z",
            ramp(
                [61.0, 52.0],
                [95.0, 72.0],
                [(0.0, 0x3cd5dc), (0.46, 0x166af4), (1.0, 0x243091)],
            ),
        )
        .fill_svg_gradient(
            "M54.7 85 Q75 85 97.3 53 V83 Q86 96 64 96 H61 Q54.7 96 54.7 90 Z",
            vertical(0x45a7ff, 0x3124a6),
        )
        .rounded_rect([74.2, 8.0, 3.6, 3.6], 1.8, c(0x10151b))
        .rounded_rect([68.0, 92.6, 16.0, 1.2], 0.6, c(0xe8edfe))
}
