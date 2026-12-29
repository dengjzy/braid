//! Simulated private network. No system adapters or real devices are used.
use rune::TextEdit;

pub const LOCAL_IP: &str = "10.88.7.1";
pub const CODE: &str = "demo-ub-join-7B";
pub const DRIVERS: [&str; 4] = ["Direct", "NetBird", "Tailscale", "ZeroTier"];

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Panel {
    Paths,
    Diagnostics,
    Events,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Dialog {
    Add,
    Invite,
    Join,
    Verify,
    Paired,
    Local,
    Path(usize),
    Reset,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Link {
    Primary,
    Backup,
    Available,
    Sleeping,
    Timeout,
    Offline,
}
impl Link {
    pub fn name(self) -> &'static str {
        match self {
            Self::Primary => "主路径",
            Self::Backup => "备用",
            Self::Available => "可用",
            Self::Sleeping => "休眠",
            Self::Timeout => "无响应",
            Self::Offline => "离线",
        }
    }
    pub fn is_up(self) -> bool {
        matches!(self, Self::Primary | Self::Backup | Self::Available)
    }
}

pub struct Peer {
    pub name: &'static str,
    pub ip: &'static str,
    pub os: &'static str,
    pub kind: &'static str,
    pub online: bool,
    pub fault: bool,
    pub tested: bool,
    pub awake: bool,
    pub events: Vec<&'static str>,
}
impl Peer {
    fn new(
        name: &'static str,
        ip: &'static str,
        os: &'static str,
        kind: &'static str,
        online: bool,
    ) -> Self {
        let events = if online {
            vec!["已建立加密会话，Direct 成为主路径。"]
        } else {
            vec!["设备离线，已停止发送连接探测。"]
        };
        Self {
            name,
            ip,
            os,
            kind,
            online,
            fault: false,
            tested: false,
            awake: false,
            events,
        }
    }
    pub fn link(&self, i: usize) -> Link {
        use Link::*;
        if !self.online {
            return Offline;
        }
        match i {
            0 if self.fault => Timeout,
            0 => Primary,
            1 if self.fault => Primary,
            1 => Backup,
            2 if self.fault => Backup,
            2 => Available,
            3 if self.kind == "ubuntu" => Timeout,
            3 if !self.awake => Sleeping,
            _ => Available,
        }
    }
    pub fn ms(&self, i: usize) -> u32 {
        (match self.kind {
            "mac" => [12, 28, 46, 64],
            "ubuntu" => [4, 23, 35, 0],
            _ => [18, 32, 48, 69],
        })[i]
    }
    pub fn primary(&self) -> usize {
        usize::from(self.fault)
    }
    pub fn probe(&mut self) {
        if self.online {
            self.tested = true;
            self.events.push(if self.fault {
                "主路无响应，NetBird 回包 3/3。"
            } else if self.kind == "ubuntu" {
                "融合回包 3/3，ZeroTier 单通道无响应。"
            } else {
                "融合回包 3/3，所有已唤醒路径可达。"
            });
        }
    }
    pub fn reconnect(&mut self) {
        self.online = true;
        self.events.push("设备上线，已建立加密会话。");
    }
    pub fn switch(&mut self) {
        if !self.online {
            return;
        }
        self.fault = !self.fault;
        self.tested = false;
        self.events.push(if self.fault {
            "Direct 中断，已切换到 NetBird。"
        } else {
            "Direct 恢复，已切回低延迟路径。"
        });
    }
    pub fn failed_path(&self) -> Option<usize> {
        (0..DRIVERS.len()).find(|&i| self.link(i) == Link::Timeout)
    }
}

pub struct State {
    pub peers: Vec<Peer>,
    pub current: usize,
    pub panel: Panel,
    pub dialog: Option<Dialog>,
    pub search: TextEdit,
    pub join: TextEdit,
    pub error: bool,
    pub mobile_list: bool,
    pub management_only: bool,
    pub copied: bool,
}
impl Default for State {
    fn default() -> Self {
        Self {
            peers: vec![
                Peer::new("MacBook Pro", "10.88.7.2", "macOS", "mac", true),
                Peer::new("Ubuntu Server", "10.88.7.3", "Linux", "ubuntu", true),
                Peer::new("Pixel 9", "10.88.7.4", "Android", "phone", true),
                Peer::new("Office PC", "10.88.7.5", "Windows", "dell", false),
            ],
            current: 0,
            panel: Panel::Paths,
            dialog: None,
            search: TextEdit::new(""),
            join: TextEdit::new(""),
            error: false,
            mobile_list: false,
            management_only: false,
            copied: false,
        }
    }
}
impl State {
    pub fn peer(&self) -> &Peer {
        &self.peers[self.current]
    }
    pub fn peer_mut(&mut self) -> &mut Peer {
        &mut self.peers[self.current]
    }
    pub fn select(&mut self, i: usize) {
        self.current = i;
        self.panel = Panel::Paths;
        self.mobile_list = false;
        self.copied = false;
        self.dialog = None;
    }
    pub fn open(&mut self, d: Dialog) {
        self.dialog = Some(d);
        self.error = false;
        self.copied = false;
        if d == Dialog::Join {
            self.join.clear();
        }
    }
    pub fn close(&mut self) {
        self.dialog = None;
        self.error = false;
        self.copied = false;
        self.join.clear();
    }
    pub fn next_device(&self) -> &'static str {
        ["ThinkPad X1", "Studio Mac", "Pixel 8"][self.peers.len().saturating_sub(4).min(2)]
    }
    pub fn joined(&mut self) {
        if self.dialog != Some(Dialog::Verify) || self.peers.len() >= 7 {
            return;
        }
        let (ip, os, kind) = [
            ("10.88.7.6", "Windows", "dell"),
            ("10.88.7.7", "macOS", "mac"),
            ("10.88.7.8", "Android", "phone"),
        ][self.peers.len() - 4];
        self.peers
            .push(Peer::new(self.next_device(), ip, os, kind, true));
        self.search.clear();
        self.join.clear();
        self.select(self.peers.len() - 1);
        self.open(Dialog::Paired);
    }
    pub fn probe(&mut self) {
        self.close();
        self.peer_mut().probe();
        self.panel = Panel::Paths;
    }
}
