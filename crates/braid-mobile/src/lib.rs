//! The OS owns VPN permission and the virtual interface. Rust owns all routes and sessions.
mod channels;
use anyhow::{ensure, Result};
use braid_core::{
    config::BraidConfig,
    engine::{BraidEngine, EngineOptions},
    identity::Identity,
    profile,
    tun::ChannelPacketDevice,
};
use std::{
    ffi::{c_char, CStr, CString},
    panic::{catch_unwind, AssertUnwindSafe},
    path::Path,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tokio::{runtime::Runtime, sync::mpsc};

struct Session {
    engine: BraidEngine,
    task: tokio::task::JoinHandle<()>,
}
#[derive(Clone)]
struct DataPlane {
    tx: mpsc::Sender<Vec<u8>>,
    rx: Arc<Mutex<std::sync::mpsc::Receiver<Vec<u8>>>>,
}
static LIVE: Mutex<Option<Session>> = Mutex::new(None);
// Packet forwarding never waits on the control-plane lifecycle lock.
static DATA: Mutex<Option<DataPlane>> = Mutex::new(None);
fn runtime() -> &'static Runtime {
    static RT: OnceLock<Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("mobile runtime")
    })
}
static JOIN: Mutex<Option<tokio::sync::oneshot::Sender<()>>> = Mutex::new(None);

fn command(dir: &Path, cmd: &str, arg: &str) -> Result<String> {
    if cmd == "pairCancel" {
        if let Some(tx) = JOIN.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = tx.send(());
        }
        return Ok("cancelled".into());
    }
    let mut guard = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    if cmd == "networkChanged" {
        if let Some(session) = guard.as_ref() {
            runtime().block_on(session.engine.handle().network_changed())?;
        }
        return Ok("refreshed".into());
    }
    if cmd == "stop" {
        *DATA.lock().unwrap_or_else(|e| e.into_inner()) = None;
        if let Some(s) = guard.take() {
            s.task.abort();
            runtime().block_on(s.engine.shutdown())?;
        }
        return Ok("stopped".into());
    }
    if cmd == "status" {
        let Some(s) = guard.as_ref() else {
            return Ok("stopped".into());
        };
        let h = s.engine.handle();
        let status = runtime().block_on(h.status())?;
        let n = status
            .peers
            .values()
            .filter(|p| {
                p.session_ids.is_some()
                    && p.links
                        .iter()
                        .any(|l| l.state.is_up() && l.rtt_ms.is_some())
            })
            .count();
        let mut lines = vec![format!(
            "{} · {}/{} 台设备有回包",
            status.overlay_ip,
            n,
            status.peers.len()
        )];
        for driver in runtime().block_on(h.components())? {
            let name = driver.driver.as_str();
            let best = status
                .peers
                .values()
                .filter(|p| p.session_ids.is_some())
                .flat_map(|p| &p.links)
                .filter(|l| {
                    l.state.is_up() && l.rtt_ms.is_some() && l.id.split('/').next() == Some(name)
                })
                .min_by_key(|l| (!l.primary, l.rtt_ms.unwrap_or_default() as u64));
            let label = if let Some(l) = best {
                format!(
                    "{} · {:.0} ms · 丢包 {:.0}%",
                    if l.primary { "主用" } else { "可用" },
                    l.rtt_ms.unwrap_or_default(),
                    100.0 * l.loss_rate
                )
            } else if driver.online {
                "等待对端回包".into()
            } else {
                "未就绪".into()
            };
            lines.push(format!("{name}   {label}"));
        }
        return Ok(lines.join("\n"));
    }
    let path = profile::init(dir)?;
    if cmd == "pairInfo" {
        return braid_core::pairing::preview(&path, arg);
    }
    if cmd == "pairJoin" {
        let engine=guard.as_ref().map(|s|s.engine.handle());
        let (tx,rx)=tokio::sync::oneshot::channel();
        {
            let mut slot=JOIN.lock().unwrap_or_else(|e| e.into_inner());
            ensure!(slot.is_none(),"已有配对请求");
            *slot=Some(tx);
        }
        drop(guard);
        let result=runtime().block_on(async {
            tokio::select! {
                biased;
                _=rx => anyhow::bail!("已取消"),
                result=braid_core::pairing::join(&path,arg,engine)=>result
            }
        });
        JOIN.lock().unwrap_or_else(|e| e.into_inner()).take();
        return result;
    }
    if cmd == "remove" {
        ensure!(guard.is_none(), "请先断开连接");
        ensure!(BraidConfig::remove_peer(&path, arg)?, "未找到此设备");
        return Ok("已从本机移除设备".into());
    }
    if cmd == "preview" {
        let (t, _) = profile::inspect(&path, arg)
            .map_err(|_| anyhow::anyhow!("卡片无效、与本机冲突或已有其他配对"))?;
        return Ok(format!(
            "{} · {}\n\n公钥\n{}",
            t.node, t.overlay_ip, t.public_key
        ));
    }
    if cmd == "dashboard" {
        let cfg = BraidConfig::load(&path)?;
        let mut peers = serde_json::Map::new();
        for (name, p) in &cfg.peers {
            peers.insert(name.clone(), serde_json::json!({"ip":p.ip}));
        }
        let mut history = Vec::new();
        if let Some(session) = guard.as_ref() {
            let h = session.engine.handle();
            let (status, events) =
                runtime().block_on(async { tokio::try_join!(h.status(), h.events(24)) })?;
            history = events;
            for (name, p) in status.peers {
                let best = p
                    .links
                    .iter()
                    .filter(|l| p.session_ids.is_some() && l.state.is_up() && l.rtt_ms.is_some())
                    .min_by_key(|l| (!l.primary, l.rtt_ms.unwrap_or_default() as u64));
                peers.insert(
                    name,
                    serde_json::json!({"ip":p.ip,"best":best,"links":p.links}),
                );
            }
        }
        return Ok(serde_json::json!({"name":cfg.node,"ip":cfg.overlay.ip,"running":guard.is_some(),"peers":peers,"events":history,"drivers":cfg.drivers.enabled_libraries().map(|(k,_)|k.as_str()).collect::<Vec<_>>(),"paired":cfg.drivers.direct.relays().next().is_some()}).to_string());
    }
    if cmd == "channel" {
        return channels::apply(&path, arg);
    }
    if cmd == "channels" {
        let cfg = BraidConfig::load(&path)?;
        let mut names = vec!["Direct"];
        names.extend(cfg.drivers.enabled_libraries().map(|(k, _)| k.as_str()));
        return Ok(names.join(" · "));
    }
    if cmd == "card" {
        return profile::card(&path);
    }
    if cmd == "accept" {
        ensure!(guard.is_none(), "请先断开连接");
        profile::accept(&path, arg)?;
        return Ok("已保存设备".into());
    }
    let cfg = BraidConfig::load(&path)?;
    if cmd == "info" {
        return Ok(format!(
            "{}|{}|{}|{}",
            cfg.overlay.ip,
            cfg.overlay.cidr.network(),
            cfg.overlay.cidr.prefix_len(),
            cfg.overlay.mtu
        ));
    }
    ensure!(
        cmd == "start" && guard.is_none(),
        "invalid session transition"
    );
    ensure!(
        !cfg.exit_node.advertise && cfg.exit_node.use_node.is_none(),
        "mobile overlay only"
    );
    let identity = Identity::load(cfg.private_key_path(dir))?;
    let opts = EngineOptions::from_config(&cfg, dir)?;
    let (device, mut port) = ChannelPacketDevice::new(cfg.overlay.mtu, 128);
    let engine = runtime().block_on(BraidEngine::start(cfg, identity, Arc::new(device), opts))?;
    let (tx, mut input) = mpsc::channel(128);
    let (output, rx) = std::sync::mpsc::sync_channel(128);
    let task = runtime().spawn(async move {
        loop {
            tokio::select! {
            Some(b)=input.recv()=>if port.send(b).await.is_err(){break},
            b=port.recv()=>match b{Some(b)=>{let _=output.try_send(b);},None=>break}
            }
        }
    });
    *guard = Some(Session { engine, task });
    *DATA.lock().unwrap_or_else(|e| e.into_inner()) = Some(DataPlane {
        tx,
        rx: Arc::new(Mutex::new(rx)),
    });
    Ok("started".into())
}
fn submit(data: &[u8]) -> bool {
    if data.len() < 20 || data.len() > 1500 || data[0] >> 4 != 4 {
        return false;
    }
    let tx = DATA
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|plane| plane.tx.clone());
    tx.is_some_and(|tx| tx.try_send(data.to_vec()).is_ok())
}
fn receive() -> Option<Vec<u8>> {
    let rx = DATA
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()?
        .rx
        .clone();
    let result = rx
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .recv_timeout(Duration::from_millis(200))
        .ok();
    result
}
fn call(dir: &str, op: &str, arg: &str) -> String {
    command(Path::new(dir), op, arg).unwrap_or_else(|e| format!("!{e}"))
}
fn cstring_or_null(value: String) -> *mut c_char {
    match CString::new(value.replace('\0', "")) {
        Ok(value) => value.into_raw(),
        Err(_) => CString::new("!internal error")
            .map_or(std::ptr::null_mut(), CString::into_raw),
    }
}
/// # Safety
/// Pass NUL-terminated UTF-8 strings, or null pointers. A null `arg` is treated as ""
/// and null `dir`/`op` return an error. Release the result once with braid_free.
#[no_mangle]
pub unsafe extern "C" fn braid_command(
    dir: *const c_char,
    op: *const c_char,
    arg: *const c_char,
) -> *mut c_char {
    let text = catch_unwind(AssertUnwindSafe(|| {
        if dir.is_null() || op.is_null() {
            return "!invalid input".to_owned();
        }
        let read = |p: *const c_char| -> String {
            if p.is_null() {
                String::new()
            } else {
                CStr::from_ptr(p).to_string_lossy().into_owned()
            }
        };
        call(&read(dir), &read(op), &read(arg))
    }))
    .unwrap_or_else(|_| "!internal error".to_owned());
    cstring_or_null(text)
}
/// # Safety
/// Pointer must come from braid_command and must not have been freed.
#[no_mangle]
pub unsafe extern "C" fn braid_free(p: *mut c_char) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if !p.is_null() {
            drop(CString::from_raw(p))
        }
    }));
}
/// # Safety
/// The buffer must contain n readable bytes.
#[no_mangle]
pub unsafe extern "C" fn braid_send(p: *const u8, n: usize) -> bool {
    catch_unwind(AssertUnwindSafe(|| {
        !p.is_null() && n <= 1500 && submit(std::slice::from_raw_parts(p, n))
    }))
    .unwrap_or(false)
}
/// # Safety
/// The buffer must contain cap writable bytes.
#[no_mangle]
pub unsafe extern "C" fn braid_receive(p: *mut u8, cap: usize) -> usize {
    catch_unwind(AssertUnwindSafe(|| {
        if p.is_null() {
            return 0;
        }
        let Some(b) = receive().filter(|b| b.len() <= cap) else {
            return 0;
        };
        std::ptr::copy_nonoverlapping(b.as_ptr(), p, b.len());
        b.len()
    }))
    .unwrap_or(0)
}

#[cfg(target_os = "android")]
mod android {
    use super::*;
    use jni::{
        objects::{JByteArray, JClass, JString},
        sys::{jbyteArray, jstring},
        JNIEnv,
    };
    #[no_mangle]
    pub extern "system" fn Java_org_braidmesh_app_Core_command(
        mut env: JNIEnv,
        _: JClass,
        d: JString,
        c: JString,
        a: JString,
    ) -> jstring {
        let result = catch_unwind(AssertUnwindSafe(|| {
            let mut get = |s: &JString| env.get_string(s).map(String::from);
            let r = match (get(&d), get(&c), get(&a)) {
                (Ok(d), Ok(c), Ok(a)) => call(&d, &c, &a),
                _ => "!invalid input".into(),
            };
            env.new_string(r).map(|s| s.into_raw()).unwrap_or_default()
        }));
        match result {
            Ok(ptr) => ptr,
            Err(_) => catch_unwind(AssertUnwindSafe(|| {
                env.new_string("!internal error")
                    .map(|s| s.into_raw())
                    .unwrap_or_default()
            }))
            .unwrap_or(std::ptr::null_mut()),
        }
    }
    #[no_mangle]
    pub extern "system" fn Java_org_braidmesh_app_Core_send(env: JNIEnv, _: JClass, b: JByteArray) {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            if let Ok(data) = env.convert_byte_array(b) {
                submit(&data);
            }
        }));
    }
    #[no_mangle]
    pub extern "system" fn Java_org_braidmesh_app_Core_read(env: JNIEnv, _: JClass) -> jbyteArray {
        catch_unwind(AssertUnwindSafe(|| {
            receive()
                .and_then(|b| env.byte_array_from_slice(&b).ok())
                .map(|a| a.into_raw())
                .unwrap_or_default()
        }))
        .unwrap_or(std::ptr::null_mut())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn take_c_string(ptr: *mut c_char) -> String {
        assert!(!ptr.is_null());
        let text = unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned();
        unsafe { braid_free(ptr) };
        text
    }

    #[test]
    fn command_rejects_null_pointers_and_treats_null_arg_as_empty() {
        let op_status = CString::new("status").unwrap();
        let op_cancel = CString::new("pairCancel").unwrap();
        let dir = CString::new("/tmp").unwrap();
        assert!(take_c_string(unsafe {
            braid_command(
                std::ptr::null(),
                op_status.as_ptr(),
                std::ptr::null(),
            )
        })
        .starts_with('!'));
        assert!(take_c_string(unsafe {
            braid_command(dir.as_ptr(), std::ptr::null(), std::ptr::null())
        })
        .starts_with('!'));
        assert_eq!(
            take_c_string(unsafe {
                braid_command(dir.as_ptr(), op_cancel.as_ptr(), std::ptr::null())
            }),
            "cancelled"
        );
        assert!(!unsafe { braid_send(std::ptr::null(), 20) });
        let out = [0u8; 32];
        assert_eq!(unsafe { braid_receive(std::ptr::null_mut(), out.len()) }, 0);
        unsafe { braid_free(std::ptr::null_mut()) };
    }

    #[test]
    fn data_plane_packets_flow_while_control_lock_is_held() {
        let (tx, mut input) = mpsc::channel(4);
        let (output, rx) = std::sync::mpsc::sync_channel(4);
        *DATA.lock().unwrap_or_else(|e| e.into_inner()) = Some(DataPlane {
            tx,
            rx: Arc::new(Mutex::new(rx)),
        });
        let control = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        let mut packet = [0u8; 20];
        packet[0] = 0x45;
        assert!(unsafe { braid_send(packet.as_ptr(), packet.len()) });
        assert_eq!(input.try_recv().unwrap(), packet.to_vec());
        assert!(output.try_send(vec![0x45; 20]).is_ok());
        let mut received = [0u8; 20];
        let n = unsafe { braid_receive(received.as_mut_ptr(), received.len()) };
        assert_eq!(n, 20);
        assert_eq!(received, [0x45; 20]);
        drop(control);
        *DATA.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}
