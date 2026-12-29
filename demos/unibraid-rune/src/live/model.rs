use super::api::{Client, Event, Report, Status};
use rune::{TextEdit, Tx, Waker};
use std::{
    net::Ipv4Addr,
    sync::mpsc::{self, Receiver, SyncSender},
    time::Duration,
};

type Result<T> = std::result::Result<T, &'static str>;
#[derive(PartialEq, Copy, Clone, Default)]
pub enum Tab {
    #[default]
    Paths,
    Diagnostics,
    Events,
}

#[derive(Clone, PartialEq)]
struct Target {
    name: String,
    ip: Ipv4Addr,
    session: Option<[u32; 2]>,
    primary: Option<String>,
}
enum Update {
    Status(Result<Status>),
    Events(Result<Vec<Event>>),
    Probe(Target, Result<Report>),
}
pub struct State {
    pub client: Client,
    pub status: Result<Status>,
    pub selected: String,
    pub events: Result<Vec<Event>>,
    pub search: TextEdit,
    pub mobile_list: bool,
    pub copied: bool,
    pub panel: Tab,
    pub probe: Option<Result<Report>>,
    pending: Option<Target>,
    pub open_error: bool,
    pub expanded: Option<String>,
    requests: Option<SyncSender<Target>>,
    updates: Option<Receiver<Update>>,
}
impl State {
    pub fn init() -> Self {
        let port = std::env::var("UNIBRAID_PANEL_PORT")
            .map(|s| {
                s.parse::<u16>().ok().filter(|p| *p > 0).unwrap_or_else(|| {
                    eprintln!("UNIBRAID_PANEL_PORT 必须在 1 到 65535 之间");
                    std::process::exit(2)
                })
            })
            .unwrap_or(7735);
        let client = Client(port);
        // One bounded read supplies the initial frame (including headless snapshots).
        Self::from_status(client, client.status())
    }
    pub fn from_status(client: Client, status: Result<Status>) -> Self {
        let mut s = Self {
            client,
            status: Err("正在连接"),
            selected: String::new(),
            events: Err("正在读取活动记录"),
            search: TextEdit::new(""),
            mobile_list: false,
            copied: false,
            panel: Tab::Paths,
            probe: None,
            pending: None,
            open_error: false,
            expanded: None,
            requests: None,
            updates: None,
        };
        s.apply(Update::Status(status));
        s
    }
    pub fn setup(&mut self, wake: Waker) {
        let (updates, rx) = mpsc::sync_channel(4);
        let (tx, requests) = mpsc::sync_channel::<Target>(1);
        self.updates = Some(rx);
        self.requests = Some(tx);
        let client = self.client;
        let ping_results = updates.clone();
        let signal = wake.clone();
        std::thread::spawn(move || {
            while let Ok(target) = requests.recv() {
                let result = client.ping(&target.name);
                if ping_results.send(Update::Probe(target, result)).is_err() {
                    break;
                }
                signal();
            }
        });
        std::thread::spawn(move || {
            loop {
                let status = client.status();
                let online = status.is_ok();
                if updates.send(Update::Status(status)).is_err() {
                    break;
                }
                wake();
                if online {
                    if updates.send(Update::Events(client.events())).is_err() {
                        break;
                    }
                    wake();
                }
                std::thread::sleep(Duration::from_secs(2));
            }
        });
    }
    pub fn poll(&mut self, _: f64, tx: &mut Tx) -> bool {
        let mut changed = false;
        while let Some(update) = self.updates.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.apply(update);
            changed = true;
        }
        if changed {
            tx.instant();
        }
        changed
    }
    fn target(&self) -> Option<Target> {
        let p = self.status.as_ref().ok()?.peers.get(&self.selected)?;
        Some(Target {
            name: self.selected.clone(),
            ip: p.ip,
            session: p.session_ids,
            primary: p.primary().map(|l| l.id.clone()),
        })
    }
    fn apply(&mut self, msg: Update) {
        match msg {
            Update::Status(status) => {
                let before = self.target();
                self.status = status;
                if let Ok(st) = &self.status {
                    if !st.peers.contains_key(&self.selected) {
                        self.selected = st
                            .peers
                            .iter()
                            .find(|(_, p)| p.reachable())
                            .map(|(name, _)| name)
                            .or_else(|| st.peers.keys().next())
                            .cloned()
                            .unwrap_or_default();
                        self.panel = Tab::Paths;
                    }
                } else {
                    self.events = Err("本机服务尚未连接");
                }
                if self.target() != before {
                    self.clear_detail();
                }
            }
            Update::Events(events) => self.events = events,
            Update::Probe(target, result) => {
                self.pending = None;
                if self.target().as_ref() == Some(&target) {
                    self.probe = Some(result);
                }
            }
        }
    }
    pub fn select(&mut self, name: &str) {
        if name != self.selected {
            self.clear_detail();
        }
        self.selected = name.to_owned();
        self.mobile_list = false;
        self.panel = Tab::Paths;
    }
    fn clear_detail(&mut self) {
        self.copied = false;
        self.probe = None;
        self.expanded = None;
    }
    pub fn pending_label(&self) -> Option<&'static str> {
        let running = self.pending.as_ref()?;
        Some(if self.target().as_ref() == Some(running) {
            "正在测试…"
        } else {
            "正在完成上次测试…"
        })
    }
    pub fn run_probe(&mut self) {
        if self.pending.is_some() {
            return;
        }
        if let (Some(requests), Some(target)) = (&self.requests, self.target()) {
            self.panel = Tab::Paths;
            if requests.try_send(target.clone()).is_ok() {
                self.pending = Some(target);
                self.probe = None;
            } else {
                self.probe = Some(Err("测试队列不可用"))
            }
        }
    }
}
