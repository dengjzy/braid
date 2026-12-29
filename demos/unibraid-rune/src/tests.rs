//! Exercise the actual Rune view and hit targets without starting a window or a network.
use super::{Dialog, Link, Panel, State, view};
use rune::{Env, Runtime};

fn demo(width: f32) -> Runtime<State> {
    let mut rt = Runtime::new(State::default(), view, (width, 820.), Env::new(false, 1.));
    rt.frame(0.);
    rt
}

#[test]
fn desktop_opens_with_device_list_and_mac_paths() {
    let rt = demo(1180.);
    assert!(rt.find("sidebar").is_some());
    assert!(rt.find("diagram").is_some());
    assert!(rt.find("back").is_none());
    assert_eq!(rt.state.peer().kind, "mac");
    assert_eq!(rt.state.panel, Panel::Paths);
    assert_eq!(rt.state.peer().link(0), Link::Primary);
    assert_eq!(rt.state.peer().link(1), Link::Backup);
    assert_eq!(rt.state.peer().link(3), Link::Sleeping);
    assert!(!rt.state.peer().tested);
    assert_eq!(rt.state.dialog, None);
}

#[test]
fn ubuntu_probe_separates_single_path_failure_from_reachability() {
    let mut rt = demo(1180.);
    rt.click("peer-1");
    assert_eq!(rt.state.peer().kind, "ubuntu");
    rt.click("diagnostics");
    assert_eq!(rt.state.panel, Panel::Diagnostics);
    rt.click("diagnostic-probe");
    assert_eq!(rt.state.panel, Panel::Paths);
    let peer = rt.state.peer();
    assert!(peer.online && peer.tested);
    assert_eq!(peer.link(0), Link::Primary);
    assert_eq!(peer.link(3), Link::Timeout);
    assert!(rt.find("path-3").is_some());
    assert!(!rt.state.peers[0].tested);
    rt.click("events");
    assert_eq!(rt.state.panel, Panel::Events);
    assert!(rt.state.peer().events.last().unwrap().contains("ZeroTier"));
}

#[test]
fn failover_preserves_address_and_invalidates_previous_probe() {
    let mut rt = demo(1180.);
    let ip = rt.state.peer().ip;
    rt.click("probe");
    assert!(rt.state.peer().tested);
    rt.click("failover");
    let peer = rt.state.peer();
    assert!(peer.online && !peer.tested);
    assert_eq!(peer.ip, ip);
    assert_eq!(peer.link(0), Link::Timeout);
    assert_eq!(peer.link(1), Link::Primary);
    assert_eq!(peer.link(2), Link::Backup);
    rt.click("probe");
    assert!(rt.state.peer().tested);
    rt.click("failover");
    let peer = rt.state.peer();
    assert_eq!(peer.ip, ip);
    assert_eq!(peer.link(0), Link::Primary);
    assert_eq!(peer.link(1), Link::Backup);
    assert!(!peer.tested);
}

#[test]
fn offline_peer_hides_probe_until_reconnected() {
    let mut rt = demo(1180.);
    rt.click("peer-3");
    let ip = rt.state.peer().ip;
    assert!(!rt.state.peer().online);
    for key in ["probe", "failover"] {
        assert!(rt.find(key).is_none(), "{key} must be hidden offline");
    }
    assert_eq!(rt.state.peer().link(0), Link::Offline);
    rt.click("online");
    assert!(rt.state.peer().online);
    assert_eq!(rt.state.peer().ip, ip);
    assert_eq!(rt.state.peer().link(0), Link::Primary);
    assert!(rt.find("online").is_none());
    rt.click("probe");
    assert!(rt.state.peer().tested);
}

#[test]
fn narrow_layout_alternates_between_list_and_selected_device() {
    let mut rt = demo(390.);
    assert!(rt.find("sidebar").is_none());
    rt.click("back");
    assert!(rt.find("diagram").is_none());
    rt.click("peer-1");
    assert_eq!(rt.state.peer().kind, "ubuntu");
    assert!(rt.find("sidebar").is_none());
    assert!(rt.find("diagram").is_some());
    rt.click("probe");
    assert!(rt.state.peer().tested);
    rt.click("back");
    rt.click("peer-0");
    assert_eq!(rt.state.peer().kind, "mac");
    assert!(!rt.state.peer().tested);
}

#[test]
fn joining_requires_a_verified_invitation_and_a_unique_address() {
    let mut s = State::default();
    let initial = s.peers.len();
    s.open(Dialog::Join);
    s.joined();
    assert_eq!(s.peers.len(), initial);
    s.open(Dialog::Verify);
    s.joined();
    assert_eq!(s.current, initial);
    assert_eq!(s.dialog, Some(Dialog::Paired));
    assert!(s.peers[..initial].iter().all(|p| p.ip != s.peer().ip));
    // A second click on the previous confirmation cannot add another peer.
    s.joined();
    assert_eq!(s.peers.len(), initial + 1);
}

#[test]
fn join_rejects_bad_code_then_offers_a_probe_of_the_new_peer() {
    let mut rt = demo(390.);
    rt.click("add-mobile");
    rt.click("join");
    rt.click("confirm");
    assert_eq!(rt.state.dialog, Some(Dialog::Join));
    assert!(rt.state.error);
    rt.click("example");
    rt.click("confirm");
    assert_eq!(rt.state.dialog, Some(Dialog::Verify));
    rt.click("confirm");
    assert_eq!(rt.state.dialog, Some(Dialog::Paired));
    assert!(!rt.state.peer().tested);
    rt.click("confirm");
    assert_eq!(rt.state.dialog, None);
    assert_eq!(rt.state.panel, Panel::Paths);
    assert_eq!(rt.state.peer().name, "ThinkPad X1");
    assert!(rt.state.peer().tested);
    assert!(!rt.state.peers[0].tested);
}

#[test]
fn invitation_can_be_declined_and_the_demo_can_be_reset() {
    let mut rt = demo(1180.);
    rt.click("add");
    rt.click("invite");
    rt.click("confirm");
    assert_eq!(rt.state.dialog, Some(Dialog::Verify));
    rt.click("cancel");
    assert_eq!(rt.state.peers.len(), 4);
    rt.click("add");
    rt.click("invite");
    rt.click("confirm");
    rt.click("confirm");
    assert_eq!(rt.state.peer().name, "ThinkPad X1");
    rt.click("cancel");
    assert_eq!(rt.state.dialog, None);
    assert!(!rt.state.peer().tested);
    rt.click("reset");
    rt.click("confirm");
    assert_eq!(rt.state.peers.len(), 4);
    assert_eq!(rt.state.current, 0);
}

#[test]
fn copying_an_address_only_marks_the_selected_device() {
    let mut rt = demo(1180.);
    assert!(!rt.state.copied);
    rt.click("copy-ip");
    assert!(rt.state.copied);
    rt.click("peer-2");
    assert_eq!(rt.state.peer().kind, "phone");
    assert!(!rt.state.copied);
    assert!(!rt.state.peer().tested);
}

#[test]
fn sleeping_path_needs_an_explicit_wake_in_this_demo() {
    let mut rt = demo(1180.);
    rt.click("probe");
    assert_eq!(rt.state.peer().link(3), Link::Sleeping);
    rt.click("path-3");
    rt.click("confirm");
    assert_eq!(rt.state.peer().link(3), Link::Available);
    assert!(rt.state.peer().tested);
}

#[test]
fn management_mode_preserves_probes_and_explains_the_network_mode() {
    let mut rt = demo(1180.);
    rt.click("settings");
    rt.click("confirm");
    assert!(rt.state.management_only);
    rt.click("probe");
    assert!(rt.state.peer().tested);
    rt.click("mode-help");
    assert_eq!(rt.state.dialog, Some(Dialog::Local));
    rt.click("confirm");
    assert!(!rt.state.management_only);
    assert!(rt.find("mode-help").is_none());
}

#[test]
fn joining_in_management_mode_offers_network_setup() {
    let mut rt = demo(1180.);
    rt.click("settings");
    rt.click("confirm");
    rt.click("add");
    rt.click("invite");
    rt.click("confirm");
    rt.click("confirm");
    assert_eq!(rt.state.dialog, Some(Dialog::Paired));
    rt.click("confirm");
    assert_eq!(rt.state.dialog, Some(Dialog::Local));
    assert!(rt.state.management_only);
    assert!(!rt.state.peer().tested);
    rt.click("confirm");
    assert!(!rt.state.management_only);
    assert_eq!(rt.state.peer().name, "ThinkPad X1");
}
