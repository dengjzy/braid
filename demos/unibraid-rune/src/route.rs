use crate::{
    diagram::{Endpoint, network},
    model::*,
    ui::*,
};
use rune::{El, Shape, canvas, col, el, row};
fn badge(i: usize, p: &Peer, main: bool, compact: bool) -> El {
    let fg = if main { BLUE } else { TEAL };
    let label = if compact {
        format!("{} ms", p.ms(i))
    } else {
        format!("{}   {} ms", DRIVERS[i], p.ms(i))
    };
    let button = row()
        .h(29.)
        .px(11.)
        .gap(6.)
        .center()
        .radius(15.)
        .border(1., c(fg).alpha(0.24))
        .fill(c(WHITE))
        .shadow(2., 4., c(fg).alpha(0.08))
        .child(dot(fg, 6.))
        .child(t(&label, 12., 580., fg));
    clickable(button, if main { "primary" } else { "backup" }, &label)
        .on_press(move |s: &mut State| s.open(Dialog::Path(i)))
}
pub fn diagram(s: &State, w: f32) -> El {
    let peer = s.peer();
    let tag = if !peer.online {
        "等待设备上线"
    } else if peer.fault {
        "已自动切换"
    } else {
        "自动选路"
    };
    let control = if peer.online {
        bare(
            "failover",
            "switch",
            if peer.fault {
                "恢复主路"
            } else {
                "模拟主路中断"
            },
            BLUE,
            |s| s.peer_mut().switch(),
        )
    } else {
        bare("online", "reset", "模拟上线", BLUE, |s| {
            s.peer_mut().reconnect()
        })
    };
    network(
        w,
        Endpoint {
            kind: "dell",
            name: "Dell Studio",
            label: "本机",
        },
        Endpoint {
            kind: peer.kind,
            name: peer.name,
            label: peer.os,
        },
        if peer.online { 2 } else { 0 },
        tag,
        control,
        |j, compact| {
            if peer.online {
                badge(peer.primary() + j, peer, j == 0, compact)
            } else {
                pill("离线", MUTED, WHITE)
            }
        },
    )
}
fn graph(i: usize) -> El {
    let sets = [
        [
            9, 8, 10, 8, 13, 7, 9, 11, 10, 12, 8, 10, 7, 9, 9, 13, 9, 8, 10, 9, 11,
        ],
        [
            8, 9, 7, 12, 8, 9, 7, 13, 9, 11, 10, 14, 10, 9, 12, 7, 8, 13, 10, 8, 11,
        ],
        [
            13, 16, 9, 10, 6, 13, 10, 11, 13, 7, 15, 12, 9, 12, 8, 14, 12, 13, 10, 14, 9,
        ],
        [
            8, 11, 15, 9, 10, 12, 7, 9, 16, 8, 13, 8, 16, 8, 10, 17, 12, 8, 7, 10, 12,
        ],
    ];
    let fg = c([BLUE, 0x169e8c, 0x8773d8, 0xdfa11e][i]);
    let points = sets[i]
        .iter()
        .enumerate()
        .map(|(x, y)| [x as f32 * 4.4, 23. - *y as f32])
        .collect::<Vec<_>>();
    let mut area = points.clone();
    area.extend([[88., 21.], [0., 21.]]);
    canvas(
        Shape::new()
            .fill(area, fg.alpha(0.085))
            .stroke(points, 1.5, fg)
            .view_box(88., 23.),
    )
    .size(88., 23.)
}
fn row_content(p: &Peer, idx: Option<usize>, w: f32) -> El {
    let head = idx.is_none();
    let i = idx.unwrap_or(0);
    let status = p.link(i);
    let (fg, bg) = match status {
        Link::Primary => (BLUE, 0xeaf0ff),
        Link::Backup => (TEAL, 0xe2f7f2),
        Link::Timeout => (BAD, 0xffebeb),
        _ => (SECOND, 0xeff2f6),
    };
    let compact = w < 620.;
    let name_w = if compact {
        (w * 0.41).min(200.)
    } else {
        w * 0.257
    };
    let state_w = if compact { w * 0.245 } else { w * 0.16 };
    let mut name = row()
        .w(name_w)
        .center_y()
        .gap(if compact { 7. } else { 12. });
    let head_txt = |label: &str| t(label, 12.5, 500., MUTED);
    if !head {
        name = name.child(emblem(i));
    }
    let mut line = row()
        .w_full()
        .h(if head { 41. } else { 62. })
        .center_y()
        .px(if compact { 3. } else { 14. });
    line = line
        .child(name.child(if head {
            head_txt("通道")
        } else {
            t(DRIVERS[i], if compact { 13. } else { 14.5 }, 560., INK)
        }))
        .child(row().w(state_w).child(if head {
            head_txt("状态")
        } else {
            pill(status.name(), fg, bg)
        }));
    let latency = if status.is_up() {
        format!("{} ms", p.ms(i))
    } else {
        "—".into()
    };
    let result = if !p.online {
        "离线"
    } else if !p.tested {
        "未测试"
    } else if status == Link::Sleeping {
        "已跳过"
    } else if status.is_up() {
        "3 / 3"
    } else {
        "0 / 3"
    };
    let stats = if compact && p.tested {
        result.to_owned()
    } else {
        latency
    };
    let mut metric = row().grow(1.).center_y().gap(13.);
    if w > 730. && !head && status.is_up() {
        metric = metric.child(graph(i));
    }
    line = line.child(metric.child(if head {
        head_txt(if compact && p.tested {
            "回包"
        } else {
            "往返延迟"
        })
    } else {
        t(
            stats,
            14.,
            510.,
            if status == Link::Timeout && p.tested {
                BAD
            } else {
                INK
            },
        )
    }));
    if !compact {
        let loss = match status {
            Link::Timeout => "100%",
            Link::Sleeping | Link::Offline => "—",
            _ => "0%",
        };
        line = line
            .child(row().w(w * 0.13).child(if head {
                head_txt("丢包率")
            } else {
                t(
                    loss,
                    14.,
                    450.,
                    if status == Link::Timeout { BAD } else { SECOND },
                )
            }))
            .child(row().w(w * 0.113).child(if head {
                head_txt("测试回包")
            } else {
                t(
                    result,
                    13.,
                    500.,
                    if !p.tested {
                        MUTED
                    } else if status.is_up() {
                        TEAL
                    } else {
                        fg
                    },
                )
            }));
    }
    if head {
        line.child(el().w(17.))
    } else {
        clickable(
            line.child(glyph("next", 17., MUTED)).radius(8.),
            &format!("path-{i}"),
            DRIVERS[i],
        )
        .on_press(move |s: &mut State| s.open(Dialog::Path(i)))
    }
}
pub fn table(p: &Peer, w: f32) -> El {
    let mut list = col().w_full().child(row_content(p, None, w));
    for i in 0..4 {
        list = list.child(rule()).child(row_content(p, Some(i), w));
    }
    let (msg, fg) = if !p.online {
        ("设备离线。请确认对端已启动 Braid。", SECOND)
    } else if p.kind == "ubuntu" && p.fault {
        ("Direct 和 ZeroTier 无响应，已切换到 NetBird。", ORANGE)
    } else if p.kind == "ubuntu" {
        (
            if p.tested {
                "融合回包 3/3，仅 ZeroTier 无响应。"
            } else {
                "ZeroTier 无响应，其他路径仍可用。"
            },
            ORANGE,
        )
    } else if p.fault {
        ("已通过 NetBird 保持连接，虚拟地址不变。", TEAL)
    } else if p.tested {
        ("融合回包 3/3。休眠路径不计入丢包。", TEAL)
    } else {
        ("休眠通道会在需要时自动唤醒。", MUTED)
    };
    list.child(rule()).child(
        row()
            .mt(15.)
            .gap(7.)
            .center_y()
            .child(glyph("info", 15., fg))
            .child(text_wrap(msg, fg)),
    )
}
fn text_wrap(s: &str, fg: u32) -> El {
    rune::text(s.to_string())
        .font(rune::TextStyle::new(12.5, 440.))
        .color(c(fg))
        .grow(1.)
        .shrink()
        .wrap()
}
