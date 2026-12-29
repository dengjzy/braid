#![forbid(unsafe_code)]
mod device_art;
mod diagram;
mod dialogs;
mod model;
mod route;
mod ui;
use model::*;
use rune::{AppSpec, Cx, El, TextStyle, col, el, row, text_input};
use ui::*;

fn side_item(i: usize, p: &Peer, selected: bool) -> El {
    let active = if selected { BLUE } else { INK };
    let badge = if p.online { 0x23be83 } else { 0xa1acbc };
    let picture = el()
        .size(37., 37.)
        .radius(11.)
        .fill(c(WHITE))
        .border(1., c(if selected { 0xdde7ff } else { LINE }))
        .center()
        .child(glyph(p.kind, 21., if selected { BLUE } else { SECOND }))
        .child(dot(badge, 11.).border(2., c(WHITE)).absolute(27., 26.));
    let mut item = row()
        .w_full()
        .h(66.)
        .px(11.)
        .radius(12.)
        .center_y()
        .gap(11.);
    if selected {
        item = item.fill(c(0xe6eeff));
    }
    item = item.child(picture).child(
        col()
            .gap(4.)
            .grow(1.)
            .shrink()
            .child(t(p.name, 14., 600., active).truncate())
            .child(t(p.ip, 12.5, 450., if selected { 0x4265bc } else { MUTED })),
    );
    if selected {
        item = item.child(glyph("next", 15., BLUE));
    }
    if p.failed_path().is_some() && !selected {
        item = item.child(glyph("alert", 15., ORANGE));
    }
    clickable(item, &format!("peer-{i}"), p.name).on_press(move |s: &mut State| s.select(i))
}
fn sidebar(s: &State, w: f32, small: bool) -> El {
    let mut list = col().w_full().gap(5.);
    let query = s.search.text.trim().to_lowercase();
    let mut count = 0;
    for (i, p) in s.peers.iter().enumerate() {
        if p.name.to_lowercase().contains(&query)
            || p.os.to_lowercase().contains(&query)
            || p.ip.contains(&query)
        {
            list = list.child(side_item(i, p, i == s.current && !small));
            count += 1;
        }
    }
    if count == 0 {
        list = list.child(para("没有匹配的设备。").ml(11.));
    }
    let mut search = row()
        .h(38.)
        .w_full()
        .px(11.)
        .gap(7.)
        .radius(9.)
        .fill(c(WHITE))
        .border(1., c(0xe0e5ed))
        .center_y()
        .child(glyph("search", 17., MUTED))
        .child(
            text_input(&s.search, TextStyle::new(13., 450.))
                .key("filter")
                .label("搜索设备")
                .color(c(INK))
                .placeholder("搜索设备或 IP", c(MUTED))
                .grow(1.)
                .shrink()
                .on_edit(|s: &mut State| &mut s.search),
        );
    if !s.search.text.is_empty() {
        search = search.child(
            clickable(
                el().size(22., 22.)
                    .center()
                    .radius(4.)
                    .child(glyph("x", 16., MUTED)),
                "clear",
                "清空搜索",
            )
            .on_press(|s: &mut State| s.search.clear()),
        );
    }
    let home = row()
        .h(62.)
        .w_full()
        .radius(10.)
        .px(9.)
        .center_y()
        .gap(11.)
        .child(
            el().size(37., 37.)
                .radius(11.)
                .fill(c(0xe7ecf6))
                .center()
                .child(glyph("monitor", 21., 0x475b7e)),
        )
        .child(
            col()
                .gap(4.)
                .child(
                    row()
                        .center_y()
                        .gap(7.)
                        .child(t("Dell Studio", 14., 620., INK))
                        .child(pill("本机", SECOND, 0xe9edf4)),
                )
                .child(t(LOCAL_IP, 12.5, 450., MUTED)),
        )
        .child(gap())
        .child(glyph("next", 15., MUTED));
    let add = clickable(
        row()
            .w_full()
            .radius(10.)
            .h(41.)
            .gap(6.)
            .center()
            .fill(c(WHITE))
            .border(1., c(0xdce3ef))
            .child(glyph("plus", 18., BLUE))
            .child(t("添加设备", 14., 570., BLUE)),
        "add",
        "添加设备",
    )
    .on_press(|s: &mut State| s.open(Dialog::Add));
    let total = s.peers.iter().filter(|p| p.online).count();
    col()
        .key("sidebar")
        .h_full()
        .w(w)
        .px(17.)
        .pt(23.)
        .pb(14.)
        .fill(c(0xf6f8fc))
        .border_sides([0., 1., 0., 0.], c(LINE))
        .child(
            row()
                .w_full()
                .center_y()
                .gap(9.)
                .pl(4.)
                .child(brand())
                .child(t("Braid", 22., 680., INK))
                .child(gap())
                .child(pill("演示", 0x627085, 0xe9edf4)),
        )
        .child(
            clickable(home.mt(20.), "local", "本机网络")
                .on_press(|s: &mut State| s.open(Dialog::Local)),
        )
        .child(rule().mt(14.))
        .child(
            row()
                .w_full()
                .center_y()
                .mt(22.)
                .px(5.)
                .child(t("我的设备", 13., 590., SECOND))
                .child(gap())
                .child(t(
                    format!("{total} / {} 在线", s.peers.len()),
                    12.,
                    460.,
                    MUTED,
                )),
        )
        .child(search.mt(13.))
        .child(
            scroll("devices")
                .mt(12.)
                .child(list)
                .child(add.mt(14.))
                .child(el().h(10.)),
        )
        .child(rule())
        .child(
            row()
                .w_full()
                .mt(10.)
                .center_y()
                .child(bare("settings", "settings", "网络模式", SECOND, |s| {
                    s.open(Dialog::Local)
                }))
                .child(gap())
                .child(bare("reset", "reset", "重置", MUTED, |s| {
                    s.open(Dialog::Reset)
                })),
        )
}

fn header(s: &State, w: f32, mobile: bool) -> El {
    let p = s.peer();
    let status = if !p.online {
        MUTED
    } else if s.management_only {
        ORANGE
    } else {
        GREEN
    };
    let mut identity = row()
        .center_y()
        .gap(12.)
        .child(t(p.name, if w < 490. { 23. } else { 27. }, 660., INK))
        .child(row().gap(6.).center_y().child(dot(status, 7.)).child(t(
            if !p.online {
                "已离线"
            } else if s.management_only {
                "仅管理模式"
            } else {
                "私网已连接"
            },
            13.,
            540.,
            status,
        )));
    if w < 350. {
        identity = identity.gap(8.);
    }
    let block = col().gap(4.).child(identity).child(
        row()
            .center_y()
            .gap(6.)
            .child(t(p.os, 13., 470., SECOND))
            .child(dot(0xabb6c6, 3.))
            .child(t(p.ip, 13., 490., SECOND)),
    );
    let mut actions = row().center_y().gap(10.);
    if s.management_only {
        actions = actions.child(action(
            "mode-help",
            "网络模式",
            "settings",
            false,
            |s| s.open(Dialog::Local),
        ));
    } else {
        actions = actions.child(copy_address(p.ip, s.dialog.is_none() && s.copied));
    }
    if p.online {
        actions = actions.child(action(
            "probe",
            if p.tested {
                "重新测试"
            } else {
                "测试连接"
            },
            "pulse",
            true,
            State::probe,
        ));
    } else {
        actions = actions.child(action("reason", "离线排查", "info", true, |s| {
            s.open(Dialog::Path(0))
        }));
    }
    let mut top = col().w_full().gap(12.);
    if mobile {
        top = top.child(
            row()
                .w_full()
                .center_y()
                .child(bare("back", "back", "设备列表", BLUE, |s| {
                    s.mobile_list = true
                }))
                .child(gap())
                .child(bare("add-mobile", "plus", "添加设备", BLUE, |s| {
                    s.open(Dialog::Add)
                })),
        );
    }
    if w < 625. {
        top.child(block).child(actions)
    } else {
        top.child(
            row()
                .w_full()
                .center_y()
                .child(block)
                .child(gap())
                .child(actions),
        )
    }
}
fn diagnostic_row(name: &str, value: impl Into<String>, ink: u32) -> El {
    row()
        .w_full()
        .center_y()
        .gap(9.)
        .h(46.)
        .child(dot(ink, 7.))
        .child(t(name, 14., 510., INK))
        .child(gap())
        .child(t(value, 13., 530., ink))
}

fn diagnostics(s: &State) -> El {
    let p = s.peer();
    let failed = p.failed_path();
    let (title, hint, fg) = if !p.online {
        (
            "设备离线",
            "检查对端网络和 Braid 进程，设备上线后再测试。",
            MUTED,
        )
    } else if s.management_only {
        (
            "仅管理模式",
            "通道可以收发探测包。要让其他应用使用私网地址，请先启用虚拟网卡。",
            ORANGE,
        )
    } else if p.fault {
        (
            "已切换到备用路径",
            "Direct 暂时无响应，NetBird 已接管流量。虚拟 IP 保持不变。",
            ORANGE,
        )
    } else if failed.is_some() {
        (
            "私网可用，部分通道异常",
            "Direct 和备用路径可用。点开异常通道查看排查建议。",
            ORANGE,
        )
    } else {
        (
            "私网连接正常",
            "主路与备用路径均可用。休眠通道可按需唤醒。",
            TEAL,
        )
    };
    let count = |state: Link| (0..DRIVERS.len()).filter(|&i| p.link(i) == state).count();
    let live = (0..DRIVERS.len()).filter(|&i| p.link(i).is_up()).count();
    let mut body = col()
        .w_full()
        .pt(15.)
        .gap(3.)
        .child(
            row()
                .center_y()
                .gap(8.)
                .child(glyph(if fg == TEAL { "shield" } else { "info" }, 19., fg))
                .child(t(title, 16., 620., INK)),
        )
        .child(para(hint))
        .child(rule().mt(8.))
        .child(diagnostic_row(
            "本机虚拟网卡",
            if s.management_only {
                "未启用"
            } else {
                "已启用"
            },
            if s.management_only { ORANGE } else { TEAL },
        ))
        .child(rule());
    let summary = if p.online {
        format!(
            "{} 可用  ·  {} 休眠  ·  {} 异常",
            live,
            count(Link::Sleeping),
            count(Link::Timeout)
        )
    } else {
        "无可用路径".to_string()
    };
    body = body
        .child(diagnostic_row(
            "通道状态",
            summary,
            if failed.is_some() {
                ORANGE
            } else if p.online {
                TEAL
            } else {
                MUTED
            },
        ))
        .child(rule())
        .child(diagnostic_row(
            "融合测试",
            if !p.online {
                "设备离线"
            } else if p.tested {
                "3 / 3 回包"
            } else {
                "待测试"
            },
            if p.tested { TEAL } else { MUTED },
        ))
        .child(rule());
    let mut controls = row().mt(12.).gap(10.).center_y();
    if p.online {
        controls = controls.child(action(
            "diagnostic-probe",
            if p.tested {
                "重新测试"
            } else {
                "测试连接"
            },
            "pulse",
            true,
            State::probe,
        ));
        if s.management_only {
            controls = controls.child(bare(
                "diagnostic-mode",
                "settings",
                "网络模式",
                BLUE,
                |s| s.open(Dialog::Local),
            ));
        } else if let Some(i) = failed {
            controls = controls.child(bare(
                "diagnostic-path",
                "",
                &format!("排查 {}", DRIVERS[i]),
                BLUE,
                move |s| s.open(Dialog::Path(i)),
            ));
        }
    } else {
        controls = controls.child(action(
            "diagnostic-offline",
            "离线排查",
            "info",
            true,
            |s| s.open(Dialog::Path(0)),
        ));
    }
    body.child(controls)
}

fn detail(s: &State, w: f32, mobile: bool) -> El {
    let pad = if mobile {
        16.
    } else if w < 780. {
        24.
    } else {
        36.
    };
    let width = w - pad * 2.;
    let p = s.peer();
    let mut tabs = row()
        .w_full()
        .center_y()
        .gap(if width < 480. { 18. } else { 31. })
        .border_sides([0., 0., 1., 0.], c(LINE));
    for (label, id, item) in [
        ("连接路径", "paths", Panel::Paths),
        ("网络诊断", "diagnostics", Panel::Diagnostics),
        ("活动记录", "events", Panel::Events),
    ] {
        let on = s.panel == item;
        let ink = if on { BLUE } else { SECOND };
        let mut tab = row().gap(6.).center().h(48.).px(2.).child(t(
            label,
            if width < 420. { 14. } else { 15. },
            if on { 620. } else { 490. },
            ink,
        ));
        if on {
            tab = tab.border_sides([0., 0., 2.5, 0.], c(BLUE));
        }
        if item == Panel::Diagnostics && (p.failed_path().is_some() || s.management_only) {
            tab = tab.child(dot(0xf19345, 6.));
        }
        tabs = tabs.child(clickable(tab, id, label).on_press(move |s: &mut State| s.panel = item));
    }
    if width > 520. {
        tabs = tabs.child(gap()).child(
            row()
                .gap(5.)
                .center_y()
                .child(glyph("shield", 15., if p.online { GREEN } else { MUTED }))
                .child(t(
                    if p.online {
                        "端到端加密"
                    } else {
                        "会话未建立"
                    },
                    12.,
                    480.,
                    MUTED,
                )),
        );
    }
    let bottom = match s.panel {
        Panel::Paths => route::table(p, width),
        Panel::Diagnostics => diagnostics(s),
        Panel::Events => {
            let mut history = col().w_full().pt(12.);
            for entry in p.events.iter().rev() {
                history = history
                    .child(
                        row()
                            .w_full()
                            .center_y()
                            .gap(14.)
                            .py(13.)
                            .child(glyph("record", 17., MUTED))
                            .child(para(*entry).shrink()),
                    )
                    .child(rule());
            }
            history
        }
    };
    scroll(&format!("detail-{}", s.current)).w(w).child(
        col()
            .w_full()
            .px(pad)
            .pt(if mobile { 10. } else { 30. })
            .pb(26.)
            .child(header(s, width, mobile))
            .child(route::diagram(s, width).mt(if mobile { 17. } else { 23. }))
            .child(tabs.mt(15.))
            .child(bottom.key(format!("tab-{:?}", s.panel))),
    )
}
fn view(s: &State, cx: &mut Cx<State>) -> El {
    let (w, h) = cx.window_size();
    let mobile = w < 785.;
    let nav = if mobile {
        w
    } else if w < 980. {
        232.
    } else {
        256.
    };
    let mut root = row().key("app").w_full().h_full().fill(c(WHITE));
    if !mobile || s.mobile_list {
        root = root.child(sidebar(s, nav, mobile));
    }
    if !mobile || !s.mobile_list {
        root = root.child(detail(s, if mobile { w } else { w - nav }, mobile).h_full());
    }
    if let Some(dialog) = s.dialog {
        root = root.child(dialogs::sheet(s, dialog, w, h));
    }
    root
}
#[cfg_attr(target_arch = "wasm32", wasm_bindgen::prelude::wasm_bindgen(start))]
pub fn start() {
    rune::run(AppSpec::<State> {
        scenes: &[
            ("ubuntu", |s| s.select(1)),
            ("tested", |s| {
                s.select(1);
                s.peer_mut().probe();
            }),
            ("add", |s| s.open(Dialog::Add)),
            ("diagnostics", |s| {
                s.select(1);
                s.peer_mut().probe();
                s.panel = Panel::Diagnostics;
            }),
            ("management", |s| s.management_only = true),
            ("offline", |s| s.select(3)),
            ("switch", |s| s.peer_mut().switch()),
            ("pair", |s| s.open(Dialog::Verify)),
        ],
        ..AppSpec::new("Braid", (1180., 780.), State::default, view)
    });
}

#[cfg(test)]
mod tests;
