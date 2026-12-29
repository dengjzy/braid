use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct Backlog(VecDeque<(Instant, String, Vec<u8>)>);
impl Backlog {
    pub fn forget(&mut self, name: &str) {
        self.0.retain(|(_, peer, _)| peer != name);
    }
    pub fn push(&mut self, now: Instant, peer: String, data: Vec<u8>) {
        if self.0.len() < 64
            && data.len() <= 2048
            && self.0.iter().filter(|(_, p, _)| *p == peer).count() < 24
        {
            self.0.push_back((now, peer, data));
        }
    }
    pub fn ready(&mut self, now: Instant, can_send: impl Fn(&str) -> bool) -> Vec<Vec<u8>> {
        let mut batch = Vec::new();
        for _ in 0..self.0.len() {
            let (at, peer, data) = self.0.pop_front().unwrap();
            if now.saturating_duration_since(at) >= Duration::from_secs(8) {
                continue;
            }
            if batch.len() < 8 && can_send(&peer) {
                batch.push(data)
            } else {
                self.0.push_back((at, peer, data))
            }
        }
        batch
    }
}
#[test]
fn bounded_fifo_expires_and_skips_unreachable() {
    let now = Instant::now();
    let mut q = Backlog::default();
    for i in 0..40 {
        q.push(now, "a".into(), vec![i])
    }
    q.push(now, "b".into(), vec![99]);
    assert_eq!(q.0.len(), 25);
    assert_eq!(q.ready(now, |p| p == "b"), vec![vec![99]]);
    assert_eq!(
        q.ready(now, |_| true),
        (0..8).map(|i| vec![i]).collect::<Vec<_>>()
    );
    assert!(q.ready(now + Duration::from_secs(8), |_| true).is_empty());
    assert!(q.0.is_empty());
}
