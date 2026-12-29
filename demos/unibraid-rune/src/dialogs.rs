//! Dialogs are simulations. Only synthetic strings can reach the clipboard.
use super::*;

fn line(key: &str, value: &str) -> El {
    row()
        .w_full()
        .center_y()
        .child(t(key, 13., 470., MUTED))
        .child(gap())
        .child(t(value, 14., 560., INK))
}
fn footer(cancel: &str, ok: &str, go: impl Fn(&mut State) + 'static) -> El {
    row()
        .w_full()
        .center_y()
        .gap(9.)
        .mt(4.)
        .child(gap())
        .child(bare("cancel", "", cancel, SECOND, State::close))
        .child(action("confirm", ok, "", true, go))
}
fn option(id: &str, name: &str, desc: &str, icon: &str, next: Dialog) -> El {
    let b = row()
        .w_full()
        .padding(13.)
        .gap(10.)
        .center_y()
        .border(1., c(LINE))
        .radius(12.)
        .child(
            el().size(35., 35.)
                .center()
                .radius(10.)
                .fill(c(PALE))
                .child(glyph(icon, 20., BLUE)),
        )
        .child(
            col()
                .grow(1.)
                .shrink()
                .gap(3.)
                .child(t(name, 15., 590., INK))
                .child(para(desc)),
        )
        .child(glyph("next", 16., MUTED));
    clickable(b, id, name).on_press(move |s: &mut State| s.open(next))
}
fn submit(s: &mut State) {
    if s.join.text.trim() == CODE {
        s.open(Dialog::Verify);
    } else {
        s.error = true;
    }
}
fn stack() -> El {
    col().w_full().gap(14.)
}
fn card() -> El {
    col()
        .w_full()
        .gap(11.)
        .fill(c(LIGHT))
        .padding(15.)
        .radius(12.)
}
fn path(p: &Peer, i: usize) -> El {
    let status = p.link(i);
    let mut summary = card().child(
        row()
            .w_full()
            .gap(10.)
            .center_y()
            .child(emblem(i))
            .child(t(DRIVERS[i], 16., 620., INK))
            .child(gap())
            .child(pill(
                status.name(),
                if status == Link::Timeout { BAD } else { SECOND },
                WHITE,
            )),
    );
    if status.is_up() {
        summary = summary.child(line("往返延迟", &format!("{} ms", p.ms(i))));
    }
    if p.tested {
        summary = summary.child(line(
            "测试回包",
            if status == Link::Sleeping {
                "已跳过"
            } else if status.is_up() {
                "3 / 3"
            } else {
                "0 / 3"
            },
        ));
    }
    let body = stack().child(summary);
    match status {
        Link::Offline => body
            .child(para(
                "还没有可用路径。检查对端的网络和 Braid 进程，再确认双方仍保留配对记录。",
            ))
            .child(footer("关闭", "模拟对端上线", |s| {
                s.peer_mut().reconnect();
                s.close();
            })),
        Link::Sleeping => body
            .child(para(
                "当前连接稳定。此通道已休眠以节省资源，常规测试会跳过它。可以单独唤醒后再测试。",
            ))
            .child(footer("取消", "唤醒并测试", |s| {
                let p = s.peer_mut();
                p.awake = true;
                p.events.push("已唤醒 ZeroTier。");
                p.probe();
                s.close();
                s.panel = Panel::Paths;
            })),
        Link::Timeout if i == 0 => body
            .child(para(
                "Direct 暂时无响应。流量已经切换到 NetBird，设备的虚拟地址保持不变。",
            ))
            .child(footer("关闭", "模拟恢复", |s| {
                s.peer_mut().switch();
                s.close();
            })),
        _ => {
            let hint = match status {
                Link::Timeout => {
                    "ZeroTier 没有回包，其他路径可用。先核对对端的受管地址和内部监听端口，再查看控制器续期记录。仅凭超时无法确定原因。"
                }
                Link::Primary => {
                    "当前流量通过这条路径传输。主路径中断时，Braid 会自动尝试备用通道。"
                }
                Link::Backup => "主路径不可用时，Braid 会优先尝试这条备用路径。",
                _ => "已建立连接。Braid 会根据延迟、丢包等指标自动选择路径。",
            };
            body.child(para(hint))
                .child(footer("关闭", "测试连接", State::probe))
        }
    }
}

fn join_form(s: &State) -> El {
    let field = text_input(&s.join, TextStyle::new(15., 490.))
        .key("invite-input")
        .label("演示邀请码")
        .w_full()
        .placeholder("输入演示邀请码", c(MUTED))
        .color(c(INK))
        .on_edit(|s: &mut State| &mut s.join)
        .on_submit(|s: &mut State, _| submit(s));
    let mut body = stack()
        .child(para("请使用下方示例。无需粘贴真实邀请码。"))
        .child(
            col()
                .w_full()
                .h(46.)
                .justify_center()
                .px(13.)
                .border(1., c(if s.error { BAD } else { BLUE }))
                .radius(10.)
                .child(field),
        );
    if s.error {
        body = body.child(t("邀请码不匹配，请填入示例。", 13., 490., BAD).key("bad-code"));
    }
    body.child(row().child(bare("example", "plus", "填入示例", BLUE, |s| {
        s.join = rune::TextEdit::new(CODE);
        s.error = false;
    })))
    .child(footer("取消", "下一步", submit))
}

fn local(s: &State) -> El {
    let (mode, button) = if s.management_only {
        ("仅管理", "模拟启用虚拟网卡")
    } else {
        ("虚拟网卡已启用", "模拟仅管理模式")
    };
    let address = row()
        .w_full()
        .center_y()
        .child(t("虚拟地址", 13., 460., MUTED))
        .child(gap())
        .child(copy("copy-local", LOCAL_IP, s.copied));
    let settings = card()
        .child(line("本机", "Dell Studio"))
        .child(address)
        .child(line("网络模式", mode))
        .child(line("路由策略", "自动选路"));
    let hint = "仅管理模式下仍可配对和测试通道。系统虚拟网卡停用后，其他应用无法使用私网地址。";
    stack()
        .child(settings)
        .child(para(hint))
        .child(para("切换只对演示生效，不会修改系统网络。"))
        .child(footer("关闭", button, |s| {
            s.management_only = !s.management_only;
            s.close();
        }))
}

fn content(s: &State, d: Dialog) -> (&'static str, El) {
    use Dialog::*;
    let p = s.peer();
    match d {
        Add if s.peers.len() >= 7 => (
            "设备已添加",
            stack()
                .child(para("三台演示设备都已加入。重置后可以再次体验添加流程。"))
                .child(footer("取消", "重置演示", |s| *s = State::default())),
        ),
        Add => (
            "添加设备",
            stack()
                .child(para("把另一台设备加入 Dell Studio 的私网。"))
                .child(option(
                    "invite",
                    "邀请另一台设备",
                    "在对端输入本机的邀请码",
                    "plus",
                    Invite,
                ))
                .child(option(
                    "join",
                    "我有邀请码",
                    "在本机输入对端的邀请码",
                    "link",
                    Join,
                ))
                .child(para("演示只使用模拟设备，不会连接真实网络。")),
        ),
        Invite => (
            "邀请另一台设备",
            stack()
                .child(para(
                    "在另一台设备上打开 Braid，选择「添加设备」中的「我有邀请码」。",
                ))
                .child(
                    card()
                        .items_center()
                        .child(t("演示邀请码", 13., 510., SECOND))
                        .child(copy("copy-code", CODE, s.copied)),
                )
                .child(para("一次性配对邀请有效期为 3 分钟。此示例仅供演示。"))
                .child(footer("取消", "模拟对端接受", |s| s.open(Verify))),
        ),
        Join => ("加入私网", join_form(s)),
        Verify => (
            "核对设备",
            stack()
                .child(para(format!(
                    "请确认 Dell Studio 与 {} 显示相同的六位数字。",
                    s.next_device()
                )))
                .child(
                    card()
                        .items_center()
                        .child(t("482  719", 34., 660., BLUE))
                        .child(t("配对核对码", 13., 470., MUTED)),
                )
                .child(para("数字一致才继续。此操作仅建立私网连接。"))
                .child(footer("不一致", "一致，加入私网", State::joined)),
        ),
        Paired => {
            let body = stack().child(
                card()
                    .child(line("新设备", p.name))
                    .child(line("虚拟地址", p.ip)),
            );
            if s.management_only {
                (
                    "已加入私网",
                    body.child(para(
                        "已完成配对。启用本机虚拟网卡后，其他应用就能使用私网地址。",
                    ))
                    .child(footer(
                        "查看设备",
                        "查看网络模式",
                        |s| s.open(Local),
                    )),
                )
            } else {
                (
                    "已加入私网",
                    body.child(para(
                        "已完成配对。测试连接，确认新设备能否通过私网收发数据。",
                    ))
                    .child(footer("查看设备", "测试连接", State::probe)),
                )
            }
        }
        Local => ("本机网络", local(s)),
        Path(i) => ("路径详情", path(p, i)),
        Reset => (
            "重置演示",
            stack()
                .child(para("清除本次演示中新加的设备和测试记录，恢复初始场景。"))
                .child(footer("取消", "重置", |s| *s = State::default())),
        ),
    }
}

pub fn sheet(s: &State, d: Dialog, w: f32, h: f32) -> El {
    let pad = if w < 380. { 16. } else { 23. };
    let width = (w - 24.).min(432.);
    let (title, body) = content(s, d);
    let window = col()
        .key(format!("sheet-{d:?}"))
        .role("dialog")
        .label(title)
        .modal(true, State::close)
        .w(width)
        .max_h((h - 24.).max(150.))
        .padding(pad)
        .gap(14.)
        .radius(18.)
        .fill(c(WHITE))
        .shadow(9., 32., c(INK).alpha(0.19))
        .child(
            row()
                .w_full()
                .center_y()
                .child(t(title, 19., 625., INK))
                .child(gap())
                .child(
                    clickable(
                        el().size(30., 30.)
                            .center()
                            .radius(8.)
                            .child(glyph("x", 19., SECOND)),
                        "close",
                        "关闭",
                    )
                    .on_press(State::close),
                ),
        )
        .child(
            col()
                .key("content")
                .w_full()
                .shrink()
                .scroll(rune::ScrollSpec {
                    stick_bottom: false,
                })
                .child(body),
        );
    el().key("backdrop")
        .absolute(0., 0.)
        .w_full()
        .h_full()
        .center()
        .fill(c(INK).alpha(0.34))
        .child(window)
}
