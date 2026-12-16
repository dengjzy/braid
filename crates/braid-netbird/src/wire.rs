//! Protobuf subset of management.proto v0.85.0 used by a userspace UDP peer.
use prost::Message;
#[derive(Clone, Message)]
pub struct Empty {}
#[derive(Clone, Message)]
pub struct Key {
    #[prost(string, tag = "1")]
    pub key: String,
}
#[derive(Clone, Message)]
pub struct Envelope {
    #[prost(string, tag = "1")]
    pub key: String,
    #[prost(bytes, tag = "2")]
    pub body: Vec<u8>,
}
#[derive(Clone, Message)]
pub struct Meta {
    #[prost(string, tag = "1")]
    pub host: String,
    #[prost(string, tag = "2")]
    pub os: String,
    #[prost(string, tag = "5")]
    pub platform: String,
    #[prost(string, tag = "7")]
    pub version: String,
}
#[derive(Clone, Message)]
pub struct Keys {
    #[prost(bytes, tag = "2")]
    pub wg: Vec<u8>,
    #[prost(bytes, tag = "3")]
    pub auth: Vec<u8>,
}
#[derive(Clone, Message)]
pub struct Login {
    #[prost(string, tag = "1")]
    pub setup: String,
    #[prost(message, optional, tag = "2")]
    pub meta: Option<Meta>,
    #[prost(message, optional, tag = "4")]
    pub keys: Option<Keys>,
}
#[derive(Clone, Message)]
pub struct SyncRequest {
    #[prost(message, optional, tag = "1")]
    pub meta: Option<Meta>,
}
#[derive(Clone, Message)]
pub struct Response {
    #[prost(message, optional, tag = "1")]
    pub config: Option<Config>,
    #[prost(message, optional, tag = "2")]
    pub local: Option<Local>,
    #[prost(message, optional, tag = "5")]
    pub map: Option<Network>,
}
#[derive(Clone, Message)]
pub struct Local {
    #[prost(string, tag = "1")]
    pub address: String,
}
#[derive(Clone, Message)]
pub struct Config {
    #[prost(message, repeated, tag = "1")]
    pub stuns: Vec<Host>,
    #[prost(message, optional, tag = "3")]
    pub signal: Option<Host>,
    #[prost(message, optional, tag = "4")]
    pub relay: Option<Relay>,
    #[prost(bytes, tag = "7")]
    pub auth: Vec<u8>,
}
#[derive(Clone, Message, PartialEq)]
pub struct Relay {
    #[prost(string, repeated, tag = "1")]
    pub urls: Vec<String>,
    #[prost(string, tag = "2")]
    pub payload: String,
    #[prost(string, tag = "3")]
    pub signature: String,
}
#[derive(Clone, Message)]
pub struct Network {
    #[prost(uint64, tag = "1")]
    pub serial: u64,
    #[prost(message, optional, tag = "2")]
    pub local: Option<Local>,
    #[prost(message, repeated, tag = "3")]
    pub peers: Vec<Peer>,
    #[prost(message, repeated, tag = "8")]
    pub rules: Vec<Rule>,
}
#[derive(Clone, Message)]
pub struct Peer {
    #[prost(string, tag = "1")]
    pub key: String,
    #[prost(string, repeated, tag = "2")]
    pub ips: Vec<String>,
    #[prost(string, tag = "4")]
    pub name: String,
}
#[derive(Clone, Message)]
pub struct Rule {
    #[prost(string, tag = "1")]
    pub ip: String,
    #[prost(int32, tag = "2")]
    pub direction: i32,
    #[prost(int32, tag = "3")]
    pub action: i32,
    #[prost(int32, tag = "4")]
    pub protocol: i32,
    #[prost(string, tag = "5")]
    pub port: String,
    #[prost(message, optional, tag = "6")]
    pub info: Option<Port>,
    #[prost(bytes, repeated, tag = "9")]
    pub sources: Vec<Vec<u8>>,
}
#[derive(Clone, Message)]
pub struct Port {
    #[prost(uint32, optional, tag = "1")]
    pub port: Option<u32>,
    #[prost(message, optional, tag = "2")]
    pub range: Option<Range>,
}
#[derive(Clone, Message)]
pub struct Range {
    #[prost(uint32, tag = "1")]
    pub start: u32,
    #[prost(uint32, tag = "2")]
    pub end: u32,
}
#[derive(Clone, Message, PartialEq)]
pub struct Host {
    #[prost(string, tag = "1")]
    pub uri: String,
    #[prost(int32, tag = "2")]
    pub protocol: i32,
}
#[derive(Clone, Message)]
pub struct Signal {
    #[prost(string, tag = "2")]
    pub key: String,
    #[prost(string, tag = "3")]
    pub remote: String,
    #[prost(bytes, tag = "4")]
    pub body: Vec<u8>,
}
#[derive(Clone, Message)]
pub struct Offer {
    #[prost(int32, tag = "1")]
    pub kind: i32,
    #[prost(string, tag = "2")]
    pub credentials: String,
    #[prost(string, tag = "4")]
    pub version: String,
    #[prost(string, tag = "8")]
    pub relay: String,
    #[prost(bytes, tag = "14")]
    pub sender: Vec<u8>,
}
