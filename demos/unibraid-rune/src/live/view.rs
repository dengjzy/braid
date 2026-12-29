use crate::{
    api::{Link, Peer, Report, Status},
    diagram::{Endpoint, network},
    model::{State, Tab},
    ui::*,
};
use rune::{Cx, El, TextStyle, Tx, col, el, row, text_input};

fn web(key: &str, label: &str, section: &'static str) -> El {
    clickable(
        row()
            .center()
            .gap(5.)
            .px(8.)
            .h(34.)
            .radius(8.)
            .child(t(label, 13., 550., BLUE))
            .child(glyph("arrow", 15., BLUE)),
        key,
        label,
    )
    .on_press(move |s: &mut State, tx: &mut Tx| {
        let url = format!("http://127.0.0.1:{}/#{section}", s.client.0);
        s.open_error = tx
            .open_url_then(&url, |s: &mut State, result, _| {
                s.open_error = result.is_err()
            })
            .is_err();
    })
}

fn sidebar(s: &State, st: &Status, width: f32) -> El {
    let mut list = col().w_full().gap(6.);
    let term = s.search.text.trim().to_lowercase();
    let mut matches = 0;
    for (name, p) in &st.peers {
        let ip = p.ip.to_string();
        if !format!("{} {} {}", name, ip, p.note.as_deref().unwrap_or_default())
            .to_lowercase()
            .contains(&term)
        {
            continue;
        }
        matches += 1;
        let active = s.selected == *name;
        let color = if active { BLUE } else { INK };
        let mut item = row()
            .w_full()
            .h(67.)
            .radius(12.)
            .center_y()
            .px(11.)
            .gap(10.);
        if active {
            item = item.fill(c(0xe6eeff));
        }
        let node = name.clone();
        list = list.child(
            clickable(
                item.child(
                    el().size(37., 37.)
                        .radius(11.)
                        .fill(c(WHITE))
                        .center()
                        .child(glyph("monitor", 20., color))
                        .child(
                            dot(if p.reachable() { GREEN } else { MUTED }, 11.)
                                .border(2., c(WHITE))
                                .absolute(27., 26.),
                        ),
                )
                .child(
                    col()
                        .gap(4.)
                        .grow(1.)
                        .shrink()
                        .child(t(name, 14., 610., color).truncate())
                        .child(t(ip, 12., 450., SECOND)),
                )
                .child(glyph(
                    if active { "next" } else { "link" },
                    15.,
                    if active { BLUE } else { MUTED },
                )),
                &format!("peer-{name}"),
                name,
            )
            .on_press(move |s: &mut State| s.select(&node)),
        );
    }
    if matches == 0 && !term.is_empty() {
        list = list.child(para("没有匹配的设备。"));
    }
    let mut search = row()
        .w_full()
        .h(39.)
        .radius(10.)
        .fill(c(WHITE))
        .border(1., c(LINE))
        .px(10.)
        .gap(7.)
        .center_y()
        .child(glyph("search", 17., MUTED))
        .child(
            text_input(&s.search, TextStyle::new(13., 450.))
                .key("filter")
                .label("搜索设备")
                .placeholder("搜索设备、备注或 IP", c(MUTED))
                .color(c(INK))
                .grow(1.)
                .shrink()
                .on_edit(|s: &mut State| &mut s.search),
        );
    if !term.is_empty() {
        search = search.child(bare("clear", "x", "", BLUE, |s| s.search.clear()));
    }
    let online = st.peers.values().filter(|p| p.reachable()).count();
    col()
        .key("devices")
        .w(width)
        .h_full()
        .px(17.)
        .py(20.)
        .fill(c(0xf6f8fc))
        .border_sides([0., 1., 0., 0.], c(LINE))
        .child(
            row()
                .w_full()
                .center_y()
                .gap(9.)
                .child(brand())
                .child(t("Braid", 22., 680., INK))
                .child(gap())
                .child(pill("实时", TEAL, 0xe2f7f2)),
        )
        .child(
            row()
                .w_full()
                .h(66.)
                .mt(17.)
                .px(9.)
                .gap(10.)
                .center_y()
                .child(
                    el().size(37., 37.)
                        .radius(10.)
                        .fill(c(0xe7ecf6))
                        .center()
                        .child(glyph("monitor", 21., SECOND)),
                )
                .child(
                    col()
                        .grow(1.)
                        .shrink()
                        .gap(3.)
                        .child(
                            row()
                                .w_full()
                                .center_y()
                                .gap(7.)
                                .child(t(&st.node, 14., 610., INK).shrink().truncate())
                                .child(pill("本机", SECOND, 0xe9edf4)),
                        )
                        .child(t(st.overlay_ip.to_string(), 13., 470., MUTED)),
                ),
        )
        .child(rule().mt(10.))
        .child(
            row()
                .w_full()
                .center_y()
                .mt(20.)
                .px(4.)
                .child(t("我的设备", 13., 570., SECOND))
                .child(gap())
                .child(t(
                    format!("{online} / {} 已连通", st.peers.len()),
                    12.,
                    440.,
                    MUTED,
                )),
        )
        .child(search.mt(12.))
        .child(
            scroll("list").mt(12.).child(list).child(
                web("add", "在网页面板添加设备", "home")
                    .mt(12.)
                    .w_full()
                    .h(42.)
                    .fill(c(WHITE))
                    .border(1., c(LINE)),
            ),
        )
        .child(rule())
        .child(web("settings", "打开网页设置", "settings").mt(9.))
        .child(if s.open_error {
            para(format!("请打开 127.0.0.1:{}", s.client.0))
        } else {
            el()
        })
}

fn driver(l: &Link) -> &str {
    match l.driver() {
        "direct" => "Direct",
        "netbird" => "NetBird",
        "zerotier" => "ZeroTier",
        "tailscale" => "Tailscale",
        "easytier" => "EasyTier",
        "vnt" => "VNT",
        other => other,
    }
}
fn route_state(l: &Link) -> (&'static str, u32, u32) {
    match l.state.as_str() {
        "up" if l.primary => ("主路径", BLUE, PALE),
        "up" if l.backup => ("备用", TEAL, 0xe2f7f2),
        "up" => ("可用", SECOND, LIGHT),
        "down" => ("断开", BAD, 0xffebeb),
        "idle" => ("待机", MUTED, LIGHT),
        "pending" | "handshaking" => ("连接中", ORANGE, 0xfff4de),
        "sleeping" | "asleep" => ("休眠", MUTED, LIGHT),
        "suspect" => ("波动", ORANGE, 0xfff4de),
        _ => ("未知", MUTED, LIGHT),
    }
}
pub(super) fn connection(st: &Status, p: &Peer) -> (&'static str, u32) {
    if st
        .exit_node
        .as_ref()
        .is_some_and(|exit| exit.tun_name.is_none())
    {
        return ("仅管理模式", ORANGE);
    }
    if p.reachable() {
        return if st.exit_node.is_some() {
            ("私网已连接", GREEN)
        } else {
            ("通道已连通", TEAL)
        };
    }
    if p.links
        .iter()
        .any(|l| l.up() || matches!(l.state.as_str(), "pending" | "handshaking"))
    {
        return ("连接中", ORANGE);
    }
    if !p.links.is_empty() && p.links.iter().all(Link::asleep) {
        return ("休眠中", MUTED);
    }
    ("未连通", MUTED)
}

fn diagram(s: &State, st: &Status, p: &Peer, w: f32) -> El {
    let routes = if p.reachable() {
        [p.primary(), p.backup()]
    } else {
        [None, None]
    };
    let count = routes.iter().flatten().count();
    network(
        w,
        Endpoint {
            kind: "dell",
            name: &st.node,
            label: "本机",
        },
        Endpoint {
            kind: "mac",
            name: &s.selected,
            label: &p.ip.to_string(),
        },
        count,
        if count > 0 {
            "自动选路"
        } else {
            "等待连接"
        },
        web("channels", "网页通道设置", "components"),
        |i, compact| {
            let Some(link) = routes[i] else {
                return pill("未连通", MUTED, WHITE);
            };
            let color = if i == 0 { BLUE } else { TEAL };
            let label = if compact {
                link.rtt()
            } else {
                format!("{}   {}", driver(link), link.rtt())
            };
            let button = row()
                .h(29.)
                .px(10.)
                .gap(6.)
                .center()
                .radius(15.)
                .border(1., c(color).alpha(0.24))
                .fill(c(WHITE))
                .shadow(2., 4., c(color).alpha(0.08))
                .child(dot(color, 6.))
                .child(t(&label, 12., 580., color));
            let id = link.id.clone();
            clickable(button, if i == 0 { "primary" } else { "backup" }, &label).on_press(
                move |s: &mut State| {
                    s.panel = Tab::Paths;
                    s.expanded = Some(id.clone());
                },
            )
        },
    )
}
fn paths(s: &State, p: &Peer, w: f32) -> El {
    let compact = w < 600.;
    let report = s.probe.as_ref().and_then(|r| r.as_ref().ok());
    let mut list = col().w_full();
    let name_width = if compact { w * 0.43 } else { w * 0.36 };
    let state_width = if compact { w * 0.22 } else { w * 0.15 };
    let label = |name: &str| t(name, 12.5, 490., MUTED);
    let mut header = row()
        .w_full()
        .h(42.)
        .px(5.)
        .center_y()
        .child(label("通道 / 路径").w(name_width))
        .child(label("状态").w(state_width))
        .child(
            label(if compact && report.is_some() {
                "回包"
            } else {
                "往返延迟"
            })
            .grow(1.),
        );
    if !compact {
        header = header
            .child(label("丢包率").w(w * 0.13))
            .child(label("测试回包").w(w * 0.15));
    }
    list = list.child(header.child(el().w(16.))).child(rule());
    let mut links = p.links.iter().collect::<Vec<_>>();
    links.sort_by_key(|l| (!l.up(), !l.primary, !l.backup, l.asleep()));
    for link in links {
        let (name, fg, bg) = route_state(link);
        let icon = match link.driver() {
            "direct" => emblem(0),
            "netbird" => emblem(1),
            "tailscale" => emblem(2),
            "zerotier" => emblem(3),
            _ => el()
                .size(34., 34.)
                .radius(10.)
                .fill(c(PALE))
                .center()
                .child(glyph("link", 20., BLUE)),
        };
        let address = link
            .id
            .split_once('/')
            .map(|(_, address)| address)
            .unwrap_or("—");
        let heading = row().w(name_width).center_y().gap(9.).child(icon).child(
            col()
                .shrink()
                .grow(1.)
                .gap(3.)
                .child(t(driver(link), 14., 580., INK).truncate())
                .child(t(address, 11.5, 450., MUTED).truncate()),
        );
        let result = report
            .map(|r| r.summary(&link.id))
            .unwrap_or_else(|| "—".into());
        let mut line = row()
            .w_full()
            .h(63.)
            .px(5.)
            .center_y()
            .child(heading)
            .child(row().w(state_width).child(pill(name, fg, bg)))
            .child(
                t(
                    if compact && report.is_some() {
                        result.clone()
                    } else {
                        link.rtt()
                    },
                    13.,
                    510.,
                    INK,
                )
                .grow(1.)
                .shrink()
                .truncate(),
            );
        if !compact {
            line = line
                .child(t(link.loss(), 13., 480., SECOND).w(w * 0.13))
                .child(t(&result, 13., 480., SECOND).w(w * 0.15).truncate());
        }
        let id = link.id.clone();
        let expanded = s.expanded.as_ref() == Some(&id);
        list = list.child(
            clickable(
                line.child(glyph(if expanded { "x" } else { "next" }, 16., MUTED))
                    .radius(8.),
                &format!("link-{id}"),
                &id,
            )
            .on_press(move |s: &mut State| {
                s.expanded = if expanded { None } else { Some(id.clone()) }
            }),
        );
        if expanded {
            list = list.child(
                col()
                    .w_full()
                    .key(format!("expanded-{}", link.id))
                    .fill(c(LIGHT))
                    .radius(9.)
                    .padding(12.)
                    .child(para(&link.id))
                    .child(para(format!(
                        "往返延迟 {}  ·  丢包 {}  ·  测试回包 {result}",
                        link.rtt(),
                        link.loss()
                    ))),
            );
        }
        list = list.child(rule());
    }
    if p.links.is_empty() {
        list = list.child(para("本机尚未发现这台设备的连接路径。").mt(14.));
    }
    list
}
fn probe_summary(report: &Report) -> String {
    format!(
        "上次融合回包 {}  ·  已跳过和缺失的样本不计入分母",
        report.summary("fused")
    )
}

fn diagnostics(st: &Status, p: &Peer) -> El {
    let interface = match &st.exit_node {
        None => "未提供网卡状态",
        Some(node) => node
            .tun_name
            .as_deref()
            .unwrap_or("未启用，其他应用无法使用虚拟地址"),
    };
    let mut body = col().w_full().mt(14.);
    let count = |pred: fn(&Link) -> bool| p.links.iter().filter(|l| pred(l)).count();
    for (key, value) in [
        ("本机虚拟网卡", interface.to_owned()),
        (
            "加密会话",
            if p.session_ids.is_some() {
                "已建立"
            } else {
                "待建立"
            }
            .to_owned(),
        ),
        (
            "通道路径",
            format!(
                "{} 可用 · {} 休眠 · {} 断开",
                count(Link::up),
                count(Link::asleep),
                count(|l| l.state == "down")
            ),
        ),
    ] {
        body = body
            .child(
                row()
                    .w_full()
                    .center_y()
                    .py(12.)
                    .gap(14.)
                    .child(t(key, 14., 540., INK))
                    .child(gap())
                    .child(para(value).shrink()),
            )
            .child(rule());
    }
    body.child(web("diagnostic-web", "在网页面板查看网络概览", "network").mt(12.))
}
fn events(s: &State) -> El {
    let Ok(events) = &s.events else {
        return col()
            .gap(8.)
            .child(para("切换记录暂不可用。").mt(14.))
            .child(web("events-web", "查看网页活动记录", "events"));
    };
    let mut history = col().w_full().mt(12.);
    let mut any = false;
    for e in events.iter().filter(|e| e.peer == s.selected) {
        any = true;
        let reason = match e.reason.as_str() {
            "link_available" => "路径可用",
            "probe_timeout" => "心跳超时",
            "better_cost" => "切至更优路径",
            "sidecar_offline" => "通道离线",
            "sidecar_sleeping" => "通道休眠",
            other => other,
        };
        let time = e.timestamp / 1000;
        let title = format!(
            "{:02}:{:02}:{:02} UTC   ·   {reason}",
            time / 3600 % 24,
            time / 60 % 60,
            time % 60
        );
        history = history
            .child(
                col()
                    .w_full()
                    .py(10.)
                    .gap(4.)
                    .child(t(title, 13., 540., SECOND))
                    .child(para(format!(
                        "{}   →   {}",
                        e.old_link.as_deref().unwrap_or("无"),
                        e.new_link.as_deref().unwrap_or("无")
                    ))),
            )
            .child(rule());
    }
    if !any {
        history = history.child(para("最近 100 条网络事件中没有该设备的切换记录。"));
    }
    history.child(web("events-web", "查看网页活动记录", "events").mt(8.))
}
fn detail(s: &State, st: &Status, p: &Peer, w: f32, mobile: bool) -> El {
    let pad = if mobile {
        16.
    } else if w < 780. {
        24.
    } else {
        36.
    };
    let width = w - 2. * pad;
    let (status, fg) = connection(st, p);
    let mut identity = col().gap(6.).shrink().child(
        row()
            .center_y()
            .gap(9.)
            .child(
                t(&s.selected, if mobile { 23. } else { 27. }, 660., INK)
                    .shrink()
                    .truncate(),
            )
            .child(dot(fg, 7.))
            .child(t(status, 13., 540., fg)),
    );
    let mut subtitle = row()
        .center_y()
        .gap(8.)
        .child(t(p.ip.to_string(), 13., 490., SECOND));
    if let Some(note) = p.note.as_deref().filter(|n| !n.is_empty()) {
        subtitle = subtitle
            .child(dot(MUTED, 3.))
            .child(t(note, 13., 470., MUTED).shrink().truncate());
    }
    identity = identity.child(subtitle);
    let mut actions = row()
        .gap(10.)
        .center_y()
        .child(copy_address(&p.ip.to_string(), s.copied));
    actions = if let Some(label) = s.pending_label() {
        actions.child(pill(label, BLUE, PALE))
    } else {
        actions.child(action(
            "probe",
            if s.probe.is_some() {
                "重新测试"
            } else {
                "测试连接"
            },
            "pulse",
            true,
            State::run_probe,
        ))
    };
    let header = if width < 625. {
        col().w_full().gap(10.).child(identity).child(actions)
    } else {
        row()
            .w_full()
            .gap(10.)
            .center_y()
            .child(identity)
            .child(gap())
            .child(actions)
    };
    let mut body = col()
        .w_full()
        .px(pad)
        .pt(if mobile { 10. } else { 30. })
        .pb(26.);
    if mobile {
        body = body.child(
            row()
                .w_full()
                .center_y()
                .mb(12.)
                .child(bare("back", "back", "设备列表", BLUE, |s| {
                    s.mobile_list = true
                }))
                .child(gap())
                .child(web("web", "打开网页面板", "home")),
        );
    }
    let mut tabs = row()
        .w_full()
        .center_y()
        .gap(if width < 480. { 18. } else { 31. })
        .border_sides([0., 0., 1., 0.], c(LINE));
    for (name, key, item) in [
        ("连接路径", "paths", Tab::Paths),
        ("网络诊断", "diagnostics", Tab::Diagnostics),
        ("活动记录", "events", Tab::Events),
    ] {
        let on = s.panel == item;
        let mut tab = row().h(48.).center().child(t(
            name,
            14.5,
            if on { 610. } else { 490. },
            if on { BLUE } else { SECOND },
        ));
        if on {
            tab = tab.border_sides([0., 0., 2.5, 0.], c(BLUE));
        }
        tabs = tabs.child(clickable(tab, key, name).on_press(move |s: &mut State| s.panel = item));
    }
    if width > 490. {
        tabs = tabs
            .child(gap())
            .child(glyph(
                "shield",
                16.,
                if p.session_ids.is_some() { TEAL } else { MUTED },
            ))
            .child(t(
                if p.session_ids.is_some() {
                    "端到端加密"
                } else {
                    "会话未建立"
                },
                12.,
                490.,
                MUTED,
            ));
    }
    body = body
        .child(header)
        .child(diagram(s, st, p, width).mt(22.))
        .child(tabs.mt(14.));
    if let Some(result) = &s.probe {
        body = body.child(
            para(match result {
                Ok(r) => probe_summary(r),
                Err(err) => format!("测试失败，{err}"),
            })
            .mt(10.)
            .key("report"),
        );
    }
    body = body.child(match s.panel {
        Tab::Paths => paths(s, p, width).key("routes"),
        Tab::Diagnostics => diagnostics(st, p).key("checks"),
        Tab::Events => events(s).key("events-list"),
    });
    scroll(&format!("detail-{}", s.selected))
        .w(w)
        .h_full()
        .child(body)
}

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let (w, _) = cx.window_size();
    let mobile = w < 785.;
    let nav = if mobile { w } else { 256. };
    let mut root = row().key("app").w_full().h_full().fill(c(WHITE));
    let st =
        match &s.status {
            Ok(st) => st,
            Err(err) => return root.center().child(
                col()
                    .w((w - 30.).min(480.))
                    .items_center()
                    .gap(14.)
                    .child(brand())
                    .child(t("Braid", 25., 650., INK))
                    .child(t(*err, 16., 560., SECOND))
                    .child(para(format!(
                        "请确认本机 Braid 服务已启动，网页面板监听 127.0.0.1:{}。正在自动重连。",
                        s.client.0
                    ))),
            ),
        };
    let peer = st.peers.get(&s.selected);
    if !mobile || s.mobile_list || peer.is_none() {
        root = root.child(sidebar(s, st, nav));
    }
    if !mobile || !s.mobile_list {
        if let Some(p) = peer {
            root = root.child(detail(s, st, p, if mobile { w } else { w - nav }, mobile));
        } else if !mobile {
            root = root.child(
                col()
                    .grow(1.)
                    .h_full()
                    .center()
                    .gap(14.)
                    .child(brand())
                    .child(t("还没有设备", 22., 630., INK))
                    .child(t("在本机网页面板邀请设备或导入邀请码。", 14., 470., MUTED))
                    .child(web("invite", "打开网页面板", "home")),
            );
        }
    }
    root
}
