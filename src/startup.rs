use crate::{mcp::Endpoint, open_terminal};
use anyhow::{Result, ensure};
use gpui::{prelude::*, *};
use serde_json::json;
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

#[derive(Default)]
pub struct Launch {
    // Quit can arrive between spawning the service and receiving its ready response.
    attached: Mutex<bool>,
    quitting: AtomicBool,
}

#[derive(Clone)]
struct Incompatible {
    endpoint: Endpoint,
    version: String,
    sessions: Vec<(String, String)>,
}
enum Connection {
    Ready(Endpoint),
    Upgrade(Incompatible),
}
impl Incompatible {
    fn message(&self) -> String {
        let names: Vec<_> = self
            .sessions
            .iter()
            .map(|(_, name)| name.as_str())
            .collect();
        let affected = if names.is_empty() {
            "当前没有活动 SSH".to_string()
        } else {
            format!("重启会断开：{}", names.join("、"))
        };
        format!(
            "窗口 {} 与后台 {} 的接口不兼容。请重启后台以使用新版功能。{affected}。",
            env!("CARGO_PKG_VERSION"),
            self.version
        )
    }
}
fn active_sessions(endpoint: &Endpoint) -> Result<Vec<(String, String)>> {
    let response = endpoint.action(
        "mcp-call",
        &json!({"name":"ssh_list_sessions","arguments":{}}),
    )?;
    let entries = response["sessions"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("无法确认活动 SSH"))?;
    let mut sessions: Vec<_> = entries
        .iter()
        .filter(|s| s["state"] != "disconnected")
        .map(|s| {
            (
                format!("{}:{}", s["session_id"], s["connection_id"]),
                s["name"].as_str().unwrap_or("SSH").to_string(),
            )
        })
        .collect();
    sessions.sort();
    Ok(sessions)
}
impl Launch {
    fn connect(&self, dir: &Path, restart: Option<Incompatible>) -> Result<Connection> {
        let mut attached = self.attached.lock().unwrap();
        if let Some(previous) = restart {
            if Endpoint::find(dir).as_ref() == Some(&previous.endpoint)
                && active_sessions(&previous.endpoint)? == previous.sessions
            {
                ensure!(!self.quitting.load(Ordering::Acquire), "应用正在退出");
                previous.endpoint.stop_instance(dir)?;
            }
        }
        let endpoint = Endpoint::ensure_until_quit(dir, || self.quitting.load(Ordering::Acquire))?;
        let info = endpoint.action("desktop-info", &json!({}))?;
        if info["desktop_protocol"].as_u64() != Some(crate::mcp::DESKTOP_PROTOCOL) {
            return Ok(Connection::Upgrade(Incompatible {
                version: info["version"].as_str().unwrap_or("未知").to_owned(),
                sessions: active_sessions(&endpoint)?,
                endpoint,
            }));
        }
        *attached = true;
        Ok(Connection::Ready(endpoint))
    }

    pub fn stop(&self, dir: &Path) {
        self.quitting.store(true, Ordering::Release);
        if *self.attached.lock().unwrap() {
            let _ = Endpoint::stop(dir);
        }
    }
}

struct Startup {
    dir: PathBuf,
    launch: Arc<Launch>,
    error: Option<String>,
    incompatible: Option<Incompatible>,
    icon: Arc<Image>,
    retry: FocusHandle,
}

pub fn open(dir: PathBuf, launch: Arc<Launch>, cx: &mut App) -> Result<()> {
    let bounds = Bounds::centered(None, size(px(600.), px(360.)), cx);
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("垒桥终端".into()),
                ..Default::default()
            }),
            is_resizable: false,
            ..Default::default()
        },
        |w, cx| {
            cx.new(|cx: &mut Context<Startup>| {
                let mut view = Startup {
                    dir,
                    launch,
                    error: None,
                    incompatible: None,
                    retry: cx.focus_handle().tab_index(0).tab_stop(true),
                    icon: Arc::new(Image::from_bytes(
                        ImageFormat::Png,
                        include_bytes!("../assets/startup-icon.png").to_vec(),
                    )),
                };
                w.on_window_should_close(cx, |w, _| {
                    w.minimize_window();
                    false
                });
                cx.spawn_in(w, async move |this, cx| {
                    loop {
                        Timer::after(Duration::from_millis(150)).await;
                        if this
                            .update(cx, |v, cx| {
                                if std::fs::remove_file(v.dir.join("show-window")).is_ok() {
                                    crate::show(cx);
                                }
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .detach();
                view.start(None, w, cx);
                view
            })
        },
    )?;
    Ok(())
}

impl Startup {
    fn start(&mut self, restart: Option<Incompatible>, window: &Window, cx: &mut Context<Self>) {
        self.error = None;
        self.incompatible = None;
        cx.notify();
        let dir = self.dir.clone();
        let launch = self.launch.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { launch.connect(&dir, restart) })
                .await;
            let _ = this.update_in(cx, |v, w, cx| {
                match result.and_then(|connection| match connection {
                    Connection::Ready(endpoint) => {
                        open_terminal(v.dir.clone(), endpoint, minimized(w), cx)?;
                        Ok(None)
                    }
                    Connection::Upgrade(info) => Ok(Some(info)),
                }) {
                    Ok(None) => w.remove_window(),
                    Ok(Some(info)) => {
                        v.error = Some(info.message());
                        v.incompatible = Some(info);
                        cx.notify();
                    }
                    Err(error) => {
                        v.error = Some(format!("{error:#}"));
                        w.focus(&v.retry);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }
}

fn minimized(window: &Window) -> bool {
    #[cfg(target_os = "macos")]
    return crate::mac_window::minimized(window);
    #[cfg(windows)]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        if let Ok(handle) = HasWindowHandle::window_handle(window)
            && let RawWindowHandle::Win32(handle) = handle.as_raw()
        {
            return unsafe {
                windows_sys::Win32::UI::WindowsAndMessaging::IsIconic(handle.hwnd.get() as _) != 0
            };
        }
        false
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = window;
        false
    }
}

impl Render for Startup {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .bg(rgb(0x101311))
            .text_color(rgb(0xe1e7e0))
            .child(img(self.icon.clone()).size(px(64.)))
            .child(
                div()
                    .mt(px(18.))
                    .text_size(px(25.))
                    .font_weight(FontWeight::MEDIUM)
                    .child("垒桥终端"),
            )
            .child(
                div()
                    .id("startup-status")
                    .mt(px(18.))
                    .max_w(px(500.))
                    .max_h(px(110.))
                    .overflow_y_scroll()
                    .text_size(px(13.))
                    .text_color(rgb(0xa4b1a6))
                    .child(
                        self.error
                            .clone()
                            .unwrap_or_else(|| "正在连接本地后台…".into()),
                    ),
            )
            .when(self.incompatible.is_some(), |root| {
                root.child(
                    div()
                        .id("upgrade-service")
                        .mt(px(10.))
                        .px(px(14.))
                        .py(px(6.))
                        .rounded(px(5.))
                        .bg(rgb(0xb5e68b))
                        .text_color(rgb(0x152010))
                        .cursor_pointer()
                        .child("重启后台并使用此版本")
                        .on_click(cx.listener(|v, _, w, cx| {
                            if let Some(old) = v.incompatible.take() {
                                v.start(Some(old), w, cx);
                            }
                        })),
                )
            })
            .when(self.error.is_some(), |root| {
                root.child(
                    div()
                        .id("retry-service")
                        .track_focus(&self.retry)
                        .mt(px(12.))
                        .px(px(18.))
                        .py(px(8.))
                        .rounded(px(5.))
                        .text_size(px(13.))
                        .bg(rgb(0xb5e68b))
                        .text_color(rgb(0x152010))
                        .cursor_pointer()
                        .child("重新尝试")
                        .on_click(cx.listener(|v, _, w, cx| {
                            if v.error.is_some() {
                                v.start(None, w, cx);
                            }
                        })),
                )
            })
            .child(
                div()
                    .mt(px(24.))
                    .text_size(px(11.))
                    .text_color(rgb(0x68776b))
                    .child("让 Agent 连通堡垒机后的主机"),
            )
            .when(cfg!(windows) && self.error.is_some(), |root| {
                root.child(
                    div()
                        .absolute()
                        .top(px(6.))
                        .right(px(12.))
                        .id("quit-startup")
                        .tab_index(0)
                        .cursor_pointer()
                        .text_size(px(12.))
                        .child("退出")
                        .on_click(|_, _, cx| cx.quit()),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{Launch, Connection, json};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    #[test]
    fn incompatible_service_is_identified_without_stopping_active_shells() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().to_owned();
        let socket = TcpListener::bind("127.0.0.1:0").unwrap();
        std::fs::write(
            dir.join("service.json"),
            json!({"port":socket.local_addr().unwrap().port(),"pid":77,"token":"fixture"})
                .to_string(),
        )
        .unwrap();
        let health = json!({"service":"bastion-bridge-gpui","pid":77,"workspace":dir});
        let server = std::thread::spawn(move || {
            for (path, response) in [
                ("/health", health),
                ("/api/desktop-info", json!({"version":"0.2.43"})),
                (
                    "/api/mcp-call",
                    json!({"sessions":[
                {"name":"GPU","session_id":"gpu","connection_id":"one","state":"manual"},
                {"name":"Offline","state":"disconnected"}]}),
                ),
            ] {
                let (mut stream, _) = socket.accept().unwrap();
                let mut reader = BufReader::new(&stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert_eq!(line.split_whitespace().nth(1), Some(path));
                let mut size = 0;
                loop {
                    line.clear();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(n) = line.strip_prefix("Content-Length: ") {
                        size = n.trim().parse().unwrap();
                    }
                }
                reader.read_exact(&mut vec![0; size]).unwrap();
                let body = response.to_string();
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        let launch = Launch::default();
        let Connection::Upgrade(old) = launch.connect(&dir, None).unwrap() else {
            panic!("expected upgrade prompt")
        };
        assert_eq!(old.version, "0.2.43");
        assert_eq!(old.sessions.len(), 1);
        assert!(old.message().contains("GPU"));
        assert!(!*launch.attached.lock().unwrap());
        server.join().unwrap();
    }
}
