//! Optional desktop entry point. Only the bound panel address crosses this boundary.
use std::net::SocketAddr;

pub(crate) use platform::Guard;

pub(crate) fn start(addr: SocketAddr) -> Option<Guard> {
    if !addr.ip().is_loopback() || addr.port() == 0 {
        return None;
    }
    platform::launch(addr)
}

#[cfg(not(windows))]
mod platform {
    use super::SocketAddr;
    #[cfg(target_os = "linux")]
    use std::process::Stdio;

    #[cfg(not(target_os = "linux"))]
    pub(crate) struct Guard;

    #[cfg(target_os = "linux")]
    pub(crate) struct Guard(tokio::task::JoinHandle<()>);

    #[cfg(target_os = "linux")]
    impl Drop for Guard {
        fn drop(&mut self) {
            self.0.abort();
        }
    }

    pub(super) fn launch(addr: SocketAddr) -> Option<Guard> {
        #[cfg(target_os = "linux")]
        if !["DISPLAY", "WAYLAND_DISPLAY"]
            .iter()
            .any(|key| std::env::var_os(key).is_some_and(|value| !value.is_empty()))
        {
            return None;
        }

        if let Err(error) = braid_core::webui::open_browser(addr) {
            eprintln!("Could not open the browser: {error}");
        }
        #[cfg(target_os = "linux")]
        {
            notification(addr)
        }
        #[cfg(not(target_os = "linux"))]
        None
    }

    #[cfg(target_os = "linux")]
    fn command(addr: SocketAddr) -> tokio::process::Command {
        let mut child = tokio::process::Command::new("/usr/bin/yad");
        child
            .args([
                "--notification",
                "--listen",
                "--image=network-workgroup",
                "--text=Braid · 打开管理页",
            ])
            .arg(format!("--command=/usr/bin/xdg-open http://{addr}/"))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        child
    }

    #[cfg(target_os = "linux")]
    fn notification(addr: SocketAddr) -> Option<Guard> {
        if !std::path::Path::new("/usr/bin/xdg-open").is_file() {
            return None;
        }
        let mut child = command(addr).spawn().ok()?;
        // Keep the pipe open for --listen, without inheriting console input.
        let pipe = child.stdin.take();
        Some(Guard(tokio::spawn(async move {
            let _ = child.wait().await;
            drop(pipe);
        })))
    }

    #[cfg(all(target_os = "linux", test))]
    #[test]
    fn helper_reopens_the_bound_port_without_launching_it() {
        let cmd = command("127.0.0.1:51427".parse().unwrap());
        let args = cmd.as_std().get_args().collect::<Vec<_>>();
        assert!(args.iter().any(|a| *a == "--listen"));
        assert_eq!(
            args.last().unwrap().to_str(),
            Some("--command=/usr/bin/xdg-open http://127.0.0.1:51427/")
        );
    }
}

#[cfg(windows)]
mod platform {
    use super::SocketAddr;
    use std::{
        cell::Cell,
        ptr::null,
        sync::mpsc::{self, Receiver, RecvTimeoutError},
        thread,
        time::Duration,
    };

    // Win32 ABI. Only the original NOTIFYICONDATAW_V1 fields are requested.
    type Handle = isize;
    #[repr(C)]
    #[derive(Default)]
    struct Message {
        window: Handle,
        id: u32,
        wparam: usize,
        lparam: isize,
        time: u32,
        point: [i32; 2],
    }
    #[repr(C)]
    struct Icon {
        size: u32,
        window: Handle,
        id: u32,
        flags: u32,
        callback: u32,
        icon: Handle,
        tip: [u16; 64],
    }
    // shellapi.h defines V1_SIZE as the offset of szTip[64].
    #[cfg(target_pointer_width = "64")]
    const _: () =
        assert!(std::mem::size_of::<Icon>() == 168 && std::mem::size_of::<Message>() == 48);
    #[cfg(target_pointer_width = "32")]
    const _: () =
        assert!(std::mem::size_of::<Icon>() == 152 && std::mem::size_of::<Message>() == 28);

    const ICON_MESSAGE: u32 = 0x8001;
    const WM_LBUTTONUP: isize = 0x0202;
    const WM_QUIT: u32 = 0x0012;
    const NIM_ADD: u32 = 0;
    const NIM_DELETE: u32 = 2;

    #[link(name = "user32")]
    extern "system" {
        fn GetShellWindow() -> Handle;
        fn CreateWindowExW(
            ex: u32,
            class: *const u16,
            title: *const u16,
            style: u32,
            x: i32,
            y: i32,
            w: i32,
            h: i32,
            parent: Handle,
            menu: Handle,
            instance: Handle,
            data: *const (),
        ) -> Handle;
        fn DestroyWindow(window: Handle) -> i32;
        fn LoadIconW(instance: Handle, name: *const u16) -> Handle;
        fn PeekMessageW(
            msg: *mut Message,
            window: Handle,
            first: u32,
            last: u32,
            remove: u32,
        ) -> i32;
        fn DispatchMessageW(msg: *const Message) -> isize;
    }
    #[link(name = "shell32")]
    extern "system" {
        fn Shell_NotifyIconW(action: u32, icon: *const Icon) -> i32;
        fn ShellExecuteW(
            window: Handle,
            verb: *const u16,
            file: *const u16,
            params: *const u16,
            dir: *const u16,
            show: i32,
        ) -> Handle;
    }
    type Callback = extern "system" fn(Handle, u32, usize, isize, usize, usize) -> isize;
    #[link(name = "comctl32")]
    extern "system" {
        fn SetWindowSubclass(window: Handle, callback: Callback, id: usize, data: usize) -> i32;
        fn DefSubclassProc(window: Handle, msg: u32, w: usize, l: isize) -> isize;
    }

    thread_local! {
        static CLICKED: Cell<bool> = const { Cell::new(false) };
    }

    extern "system" fn on_message(
        window: Handle,
        msg: u32,
        w: usize,
        l: isize,
        _: usize,
        _: usize,
    ) -> isize {
        if msg == ICON_MESSAGE {
            if w == 1 && l == WM_LBUTTONUP {
                CLICKED.set(true);
            }
            return 0;
        }
        // SAFETY: forward the unmodified callback arguments on the owner thread.
        unsafe { DefSubclassProc(window, msg, w, l) }
    }

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain([0]).collect()
    }

    fn open(url: &[u16]) {
        // SAFETY: only a NUL-terminated URL constructed from the loopback socket.
        if unsafe { ShellExecuteW(0, null(), url.as_ptr(), null(), null(), 1) } <= 32 {
            eprintln!("无法打开浏览器，请使用终端显示的管理页地址。");
        }
    }

    pub(crate) struct Guard(mpsc::Sender<()>, Option<thread::JoinHandle<()>>);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = self.0.send(());
            if let Some(task) = self.1.take() {
                let _ = task.join();
            }
        }
    }

    pub(super) fn launch(addr: SocketAddr) -> Option<Guard> {
        // SAFETY: no arguments or ownership transfer. Skip non-interactive sessions.
        if unsafe { GetShellWindow() } == 0 {
            return None;
        }
        let url = wide(&format!("http://{addr}/"));
        open(&url);
        let (stop, rx) = mpsc::channel();
        let task = thread::Builder::new()
            .name("braid-tray".into())
            .spawn(move || run(&url, rx))
            .ok()?;
        Some(Guard(stop, Some(task)))
    }

    fn run(url: &[u16], stop: Receiver<()>) {
        // SAFETY: the invisible system STATIC window, subclass, and message loop
        // all live on this thread. No pointer to Rust state escapes to Windows.
        unsafe {
            let window = CreateWindowExW(
                0,
                wide("STATIC").as_ptr(),
                null(),
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                null(),
            );
            if window == 0 {
                return;
            }
            let mut icon = Icon {
                size: std::mem::size_of::<Icon>() as u32,
                window,
                id: 1,
                flags: 1 | 2 | 4, // NIF_MESSAGE | NIF_ICON | NIF_TIP
                callback: ICON_MESSAGE,
                icon: LoadIconW(0, 32512usize as *const u16), // shared IDI_APPLICATION
                tip: [0; 64],
            };
            let tip = wide("Braid · 打开管理页");
            icon.tip[..tip.len()].copy_from_slice(&tip);
            if icon.icon != 0
                && SetWindowSubclass(window, on_message, 1, 0) != 0
                && Shell_NotifyIconW(NIM_ADD, &icon) != 0
            {
                let mut msg = Message::default();
                'pump: while matches!(
                    stop.recv_timeout(Duration::from_millis(120)),
                    Err(RecvTimeoutError::Timeout)
                ) {
                    // Bound each batch so a busy message queue cannot postpone shutdown.
                    for _ in 0..64 {
                        if PeekMessageW(&mut msg, 0, 0, 0, 1) == 0 {
                            break;
                        }
                        if msg.id == WM_QUIT {
                            break 'pump;
                        }
                        DispatchMessageW(&msg);
                    }
                    if CLICKED.replace(false) {
                        open(url);
                    }
                }
                Shell_NotifyIconW(NIM_DELETE, &icon);
            }
            DestroyWindow(window);
        }
    }
}

#[cfg(test)]
#[test]
fn rejects_non_panel_addresses_before_using_desktop() {
    for addr in ["0.0.0.0:7735", "192.0.2.1:7735", "[::1]:0"] {
        assert!(start(addr.parse().unwrap()).is_none());
    }
}
