#![cfg_attr(all(windows, not(feature = "smoke")), windows_subsystem = "windows")]

#[cfg(not(any(windows, target_os = "macos")))]
fn main() {
    eprintln!(
        "The desktop UI currently targets Windows and macOS. Run cargo test --lib to test the DSP engine."
    );
}

#[cfg(any(windows, target_os = "macos"))]
mod aac;
#[cfg(any(windows, target_os = "macos"))]
mod export;
#[cfg(any(windows, target_os = "macos"))]
mod movie;
#[cfg(any(windows, target_os = "macos"))]
mod platform;

#[cfg(any(windows, target_os = "macos"))]
const MAX_CHUNK: usize = 16 * 1024 * 1024;

#[cfg(any(windows, target_os = "macos"))]
mod desktop {
    use crate::platform::{self, AppPaths};
    use std::{
        collections::HashMap,
        path::PathBuf,
        sync::{
            atomic::{AtomicBool, AtomicU32, Ordering},
            Arc, Mutex,
        },
        thread,
    };
    #[cfg(windows)]
    use tao::platform::windows::{IconExtWindows, WindowBuilderExtWindows};
    #[cfg(windows)]
    use tao::window::Icon;
    use tao::{
        dpi::LogicalSize,
        event::{Event, WindowEvent},
        event_loop::{ControlFlow, EventLoopBuilder},
        window::{Theme, WindowBuilder},
    };
    use wry::{
        http::{Request, Response},
        RequestAsyncResponder, WebViewBuilder,
    };
    #[cfg(windows)]
    use wry::{WebContext, WebViewBuilderExtWindows};

    const PAGE: &str = include_str!("../Phonalyze.html");
    const ORIGIN: &str = "https://phonalyze.localhost/";
    const MAX_ANALYZE_BYTES: usize = 512 * 1024 * 1024;
    const WORKLET_JS: &str = include_str!("../worklet.js");

    struct Job {
        id: u64,
        done: AtomicU32,
        cancelled: AtomicBool,
    }

    struct Upload {
        id: u64,
        mode: String,
        rate: u32,
        channels: usize,
        expected: usize,
        sequence: usize,
        bytes: Vec<u8>,
    }

    #[derive(Default)]
    struct Shared {
        active: Mutex<Option<Arc<Job>>>,
        upload: Mutex<Option<Upload>>,
        exports: Mutex<HashMap<u64, crate::export::ExportFile>>,
    }

    impl Shared {
        fn shutdown(&self) {
            let _upload = self.upload.lock().unwrap().take();
            self.exports.lock().unwrap().clear();
        }

        fn take_upload(&self, id: u64) -> Option<Upload> {
            self.upload
                .lock()
                .unwrap()
                .take_if(|upload| upload.id == id)
        }

        fn append_upload(
            &self,
            id: u64,
            seq: usize,
            data: &[u8],
        ) -> Result<(), (u16, &'static str)> {
            let mut upload = self.upload.lock().unwrap();
            let state = upload.as_mut().ok_or((422, "分析任务已取消或结束"))?;
            if state.id != id {
                return Err((409, "分析任务不匹配"));
            }
            if seq != state.sequence
                || data.is_empty()
                || data.len() > crate::MAX_CHUNK
                || state.bytes.len().saturating_add(data.len()) > state.expected
            {
                let discarded = upload.take();
                drop(upload);
                drop(discarded);
                return Err((422, "音频传输分片不完整或超出大小限制"));
            }
            state.bytes.extend_from_slice(data);
            state.sequence += 1;
            Ok(())
        }
    }

    fn reply(
        res: RequestAsyncResponder,
        status: u16,
        content_type: &str,
        data: impl Into<Vec<u8>>,
    ) {
        let resp = Response::builder()
            .status(status)
            .header("Content-Type", content_type)
            .header("Cache-Control", "no-store")
            .header("X-Content-Type-Options", "nosniff")
            .header(
                "Content-Security-Policy",
                "default-src 'none'; script-src 'unsafe-inline' 'self'; style-src 'unsafe-inline'; worker-src blob:; connect-src 'self'; img-src data: blob:; media-src blob:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'",
            )
            .body(data.into())
            .unwrap();
        res.respond(resp);
    }

    fn start_analysis(
        resp: RequestAsyncResponder,
        shared: Arc<Shared>,
        home: PathBuf,
        task: Upload,
    ) {
        let plain = "text/plain; charset=utf-8";
        let job = Arc::new(Job {
            id: task.id,
            done: AtomicU32::new(0),
            cancelled: AtomicBool::new(false),
        });
        let busy = {
            let mut state = shared.active.lock().unwrap();
            if state.is_some() {
                true
            } else {
                *state = Some(job.clone());
                false
            }
        };
        if busy {
            return reply(resp, 409, plain, "已有分析任务运行中");
        }
        thread::spawn(move || {
            let output = std::panic::catch_unwind(|| {
                phonalyze::process(
                    &home,
                    &task.mode,
                    task.rate,
                    task.channels,
                    task.bytes,
                    &mut |v| {
                        job.done.store((v * 1000.) as u32, Ordering::Relaxed);
                        !job.cancelled.load(Ordering::Relaxed)
                    },
                )
            })
            .unwrap_or_else(|_| Err("本地分析引擎异常，请检查运行库或切换到快速分离".to_string()));
            shared.active.lock().unwrap().take();
            match output {
                Ok(data) => reply(resp, 200, "application/octet-stream", data),
                Err(e) => reply(resp, 422, plain, e),
            }
        });
    }

    fn handle(
        req: Request<Vec<u8>>,
        resp: RequestAsyncResponder,
        shared: Arc<Shared>,
        paths: AppPaths,
    ) {
        let path = req.uri().path();
        let plain = "text/plain; charset=utf-8";
        if path == "/" && req.method() == "GET" {
            return reply(resp, 200, "text/html; charset=utf-8", PAGE);
        }
        if path == "/engine/worklet.js" && req.method() == "GET" {
            return reply(resp, 200, "text/javascript; charset=utf-8", WORKLET_JS);
        }
        // Wry intercepts requests inside this one WebView. No listening TCP port.
        let parts: Vec<_> = path.split('/').collect();
        if parts.get(1) != Some(&"engine") || req.headers().get("x-phonalyze").is_none() {
            return reply(resp, 404, plain, "Not found");
        }
        let id = parts
            .get(3)
            .and_then(|val| val.parse::<u64>().ok())
            .unwrap_or(0);
        let home = paths.exe_dir().to_owned();
        match parts.get(2).copied() {
            #[cfg(local_demo)]
            Some("demo") if req.method() == "GET" => {
                let (mime, bytes): (&str, &'static [u8]) = match parts.get(3).copied() {
                    Some("song") => (
                        "audio/mpeg",
                        include_bytes!(concat!(env!("PHONALYZE_DEMO_DIR"), "/song.mp3")),
                    ),
                    Some("analysis") => (
                        "application/octet-stream",
                        include_bytes!(concat!(env!("PHONALYZE_DEMO_DIR"), "/analysis.bin")),
                    ),
                    _ => return reply(resp, 404, plain, "Not found"),
                };
                thread::spawn(move || reply(resp, 200, mime, bytes));
            }
            Some("movie") if req.method() == "POST" && path == "/engine/movie/reveal" => {
                thread::spawn(move || match crate::movie::show_folder() {
                    Ok(()) => reply(resp, 200, plain, "ok"),
                    Err(e) => reply(resp, 422, plain, e),
                });
            }
            #[cfg(target_os = "macos")]
            Some("movie")
                if req.method() == "POST" && parts.len() == 6 && parts[4].starts_with("aac-") =>
            {
                let cmd = parts[4].to_owned();
                let n = parts[5].parse().unwrap_or(usize::MAX);
                let data = req.into_body();
                thread::spawn(
                    move || match crate::movie::aac_request(id, &cmd, n, &data) {
                        Ok((mime, body)) => reply(resp, 200, mime, body),
                        Err(e) => reply(resp, 422, plain, e),
                    },
                );
            }
            Some("movie") if req.method() == "POST" && parts.len() == 6 => {
                let cmd = parts[4].to_owned();
                let n = parts[5].parse().unwrap_or(usize::MAX);
                let data = req.into_body();
                let roots = paths.export_roots(cfg!(feature = "smoke"));
                thread::spawn(
                    move || match crate::movie::request(id, &cmd, n, &data, roots) {
                        Ok(path) => reply(resp, 200, plain, path),
                        Err(e) => reply(resp, 422, plain, e),
                    },
                );
            }
            #[cfg(feature = "smoke")]
            Some("video-test") if req.method() == "GET" => {
                if let Some(file) = std::env::var_os("PHONALYZE_VIDEO_TEST") {
                    if let Ok(data) = std::fs::read(file) {
                        return reply(resp, 200, "audio/mpeg", data);
                    }
                }
                reply(resp, 404, plain, "No test audio")
            }
            Some("export") if req.method() == "POST" && parts.len() == 6 => {
                let cmd = parts[4].to_owned();
                let n = parts[5].parse().unwrap_or(usize::MAX);
                let data = req.into_body();
                let roots = paths.export_roots(cfg!(feature = "smoke"));
                thread::spawn(move || {
                    let result = crate::export::request(
                        &mut shared.exports.lock().unwrap(),
                        id,
                        &cmd,
                        n,
                        &data,
                        roots,
                    );
                    match result {
                        Ok(path) => reply(resp, 200, plain, path),
                        Err(e) => reply(resp, 422, plain, e),
                    }
                });
            }
            Some("install") if req.method() == "POST" => {
                static BUSY: AtomicBool = AtomicBool::new(false);
                if BUSY.swap(true, Ordering::AcqRel) {
                    return reply(resp, 409, plain, "正在下载模型");
                }
                thread::spawn(move || {
                    let result = phonalyze::mdx::install(&home);
                    BUSY.store(false, Ordering::Release);
                    match result {
                        Ok(()) => reply(resp, 200, plain, "ok"),
                        Err(e) => reply(resp, 422, plain, e),
                    }
                });
            }
            Some("status") | Some("cancel") => {
                if parts[2] == "cancel" {
                    shared.take_upload(id);
                }
                let progress = {
                    let state = shared.active.lock().unwrap();
                    if let Some(job) = state.as_ref().filter(|job| job.id == id) {
                        if parts[2] == "cancel" {
                            job.cancelled.store(true, Ordering::Relaxed);
                        }
                        job.done.load(Ordering::Relaxed).to_string()
                    } else {
                        "0".to_owned()
                    }
                };
                reply(resp, 200, plain, progress);
            }
            Some("analyze-begin") if parts.len() == 8 && id != 0 && req.method() == "POST" => {
                let mode = parts[4].to_owned();
                let rate = parts[5].parse::<u32>().unwrap_or(0);
                let channels = parts[6].parse::<usize>().unwrap_or(0);
                let expected = parts[7].parse::<usize>().unwrap_or(0);
                let planes = channels.saturating_add(usize::from(mode == "stem"));
                if !matches!(mode.as_str(), "dsp" | "stem" | "mdx" | "dry")
                    || !(1..=2).contains(&channels)
                    || !(8000..=96000).contains(&rate)
                    || expected == 0
                    || expected > MAX_ANALYZE_BYTES
                    || !expected.is_multiple_of(4 * planes)
                {
                    return reply(
                        resp,
                        422,
                        plain,
                        "音频为空、格式无效或解码后的音频过长，请分段导入",
                    );
                }
                let result: Result<(), (u16, &'static str)> = (|| {
                    if shared.active.lock().unwrap().is_some() {
                        return Err((409, "已有分析任务运行中"));
                    }
                    let mut upload = shared.upload.lock().unwrap();
                    if upload.is_some() {
                        return Err((409, "已有分析任务运行中"));
                    }
                    let mut bytes = Vec::new();
                    if bytes.try_reserve_exact(expected).is_err() {
                        return Err((422, "可用内存不足，请分段导入较短的音频"));
                    }
                    *upload = Some(Upload {
                        id,
                        mode,
                        rate,
                        channels,
                        expected,
                        sequence: 0,
                        bytes,
                    });
                    Ok(())
                })();
                match result {
                    Ok(()) => reply(resp, 200, plain, "ok"),
                    Err((status, msg)) => reply(resp, status, plain, msg),
                }
            }
            Some("analyze-append") if parts.len() == 5 && id != 0 && req.method() == "POST" => {
                let seq = parts[4].parse::<usize>().unwrap_or(usize::MAX);
                let data = req.into_body();
                thread::spawn(move || match shared.append_upload(id, seq, &data) {
                    Ok(()) => reply(resp, 200, plain, "ok"),
                    Err((status, msg)) => reply(resp, status, plain, msg),
                });
            }
            Some("analyze-run") if parts.len() == 4 && id != 0 && req.method() == "POST" => {
                let Some(task) = shared.take_upload(id) else {
                    return reply(resp, 422, plain, "分析任务已取消或结束");
                };
                if task.bytes.len() != task.expected {
                    return reply(resp, 422, plain, "音频数据未完整传输");
                }
                start_analysis(resp, shared, home, task);
            }
            _ => reply(resp, 404, plain, "Not found"),
        }
    }

    pub fn run() -> Result<(), Box<dyn std::error::Error>> {
        let paths = AppPaths::current()?;
        #[cfg(windows)]
        let mut context = {
            let home = paths.exe_dir();
            let data = PathBuf::from(
                std::env::var_os("LOCALAPPDATA")
                    .unwrap_or_else(|| std::env::temp_dir().into_os_string()),
            )
            .join("Phonalyze");
            // A portable build can isolate WebView2 from a blocked system profile.
            // Only opt in explicitly, never silently switch an existing library.
            let portable = home.join("portable.ini").is_file() && !cfg!(feature = "smoke");
            // WebView2 starts helper processes during construction. Give them a
            // writable temp path independent of the shell's TEMP/TMP settings.
            // Do this before starting any threads, leaving the profile untouched.
            let local_temp = home.join("RuntimeTemp");
            let temp = if portable && std::fs::create_dir_all(&local_temp).is_ok() {
                local_temp
            } else {
                data.join("Temp")
            };
            if !cfg!(feature = "smoke") {
                std::fs::create_dir_all(&temp)?;
                std::env::set_var("TEMP", &temp);
                std::env::set_var("TMP", &temp);
            }
            let profile = if cfg!(feature = "smoke") {
                std::env::temp_dir().join(format!("Phonalyze-test-{}", std::process::id()))
            } else if portable {
                home.join("UserData")
            } else {
                data.join("WebView")
            };
            WebContext::new(Some(profile))
        };

        let threads = thread::available_parallelism()
            .map_or(2, usize::from)
            .saturating_sub(1)
            .clamp(1, 8);
        let _ = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build_global();
        let event_loop = EventLoopBuilder::<String>::with_user_event().build();
        #[cfg(target_os = "macos")]
        platform::install_macos_menu();

        let minimum = LogicalSize::new(860u32, 640u32);
        let normal = LogicalSize::new(1440u32, 860u32);
        let initial = event_loop.primary_monitor().map_or(normal, |monitor| {
            // Convert before clamping: at 150% scaling a 1920 px display has
            // 1280 logical pixels. Leave room for borders, title bar and taskbar.
            let screen = monitor.size().to_logical::<u32>(monitor.scale_factor());
            LogicalSize::new(
                screen
                    .width
                    .saturating_sub(64)
                    .clamp(minimum.width, normal.width),
                screen
                    .height
                    .saturating_sub(96)
                    .clamp(minimum.height, normal.height),
            )
        });
        let win_builder = WindowBuilder::new()
            .with_title("Phonalyze  ·  音高工作台")
            .with_theme(Some(Theme::Dark))
            .with_inner_size(initial)
            .with_min_inner_size(minimum)
            .with_visible(false);
        #[cfg(windows)]
        let win_builder = {
            let icon = Icon::from_resource(1, None).ok();
            win_builder
                .with_window_icon(icon.clone())
                .with_taskbar_icon(icon)
        };
        let window = win_builder.build(&event_loop)?;

        let shared = Arc::new(Shared::default());
        let shared_protocol = shared.clone();
        let paths_protocol = paths.clone();
        let init = format!(
            "window.phonalyzeDesktop=Object.freeze({{version:'{}',platform:'{}',mdx:{},threads:{},localDemo:{},aacFallback:{}}});",
            env!("CARGO_PKG_VERSION"),
            platform::platform_name(),
            phonalyze::mdx::available(paths.exe_dir()),
            threads,
            cfg!(local_demo),
            cfg!(target_os = "macos"),
        );

        #[cfg(windows)]
        let builder = WebViewBuilder::new_with_web_context(&mut context).with_https_scheme(true);
        #[cfg(target_os = "macos")]
        let builder = {
            let b = WebViewBuilder::new()
                .with_background_throttling(wry::BackgroundThrottlingPolicy::Disabled);
            #[cfg(feature = "smoke")]
            let b = {
                use wry::WebViewBuilderExtDarwin;
                if !objc2::available!(macos = 14.0) {
                    return Err("测试需要 macOS 14 或更高版本以隔离曲库".into());
                }
                // WebKit's private store cannot save audio files in IndexedDB.
                // Reset only the dedicated smoke profile before the app opens its library.
                b.with_data_store_identifier(*b"Phonalyze-Smoke1")
                    .with_initialization_script(
                        "localStorage.clear(); indexedDB.deleteDatabase('phonalyze-studio');",
                    )
            };
            b
        };
        let builder = builder
            .with_background_color((16, 17, 22, 255))
            .with_initialization_script(init)
            .with_url("phonalyze://localhost/")
            .with_navigation_handler(|url| url == ORIGIN || url == "phonalyze://localhost/")
            .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
            .with_autoplay(true)
            .with_asynchronous_custom_protocol("phonalyze".into(), move |_, req, resp| {
                handle(req, resp, shared_protocol.clone(), paths_protocol.clone())
            });

        #[cfg(feature = "smoke")]
        let builder = {
            let proxy = event_loop.create_proxy();
            let timer = proxy.clone();
            let song = std::env::var_os("PHONALYZE_VIDEO_TEST").map(PathBuf::from);
            let timeout = if song.is_some() { 7200 } else { 300 };
            let name = song
                .as_deref()
                .and_then(|p| p.file_name())
                .map(|p| p.to_string_lossy());
            let clip = std::env::var("PHONALYZE_VIDEO_CLIP")
                .ok()
                .and_then(|v| serde_json::from_str::<[f64; 2]>(&v).ok());
            let test = format!(
                "window.videoTestSong={};window.videoTestClip={};",
                serde_json::to_string(&name).unwrap(),
                serde_json::to_string(&clip).unwrap()
            );
            thread::spawn(move || {
                thread::sleep(std::time::Duration::from_secs(timeout));
                let _ = timer.send_event("FAIL timeout".into());
            });
            builder
                .with_initialization_script(test)
                .with_initialization_script(include_str!("../tests/webview-smoke.js"))
                .with_ipc_handler(move |msg| {
                    let _ = proxy.send_event(msg.into_body());
                })
        };
        #[cfg(not(feature = "smoke"))]
        let builder = {
            let proxy = event_loop.create_proxy();
            let ready = Arc::new(AtomicBool::new(false));
            let check = ready.clone();
            thread::spawn(move || {
                thread::sleep(std::time::Duration::from_secs(30));
                if !check.load(Ordering::Acquire) {
                    platform::startup_error(&std::io::Error::other(
                        "等待工作台加载超时。请关闭其他 Phonalyze 窗口后重启。",
                    ));
                    std::process::exit(1);
                }
            });
            builder.with_ipc_handler(move |msg| {
                if msg.body() == "workspace-ready" {
                    ready.store(true, Ordering::Release);
                    let _ = proxy.send_event(msg.into_body());
                }
            })
        };
        let _webview = builder.build(&window)?;
        event_loop.run(move |event, _, flow| {
            *flow = ControlFlow::Wait;
            match event {
                Event::WindowEvent {
                    event: WindowEvent::CloseRequested,
                    ..
                } => {
                    shared.shutdown();
                    crate::movie::shutdown();
                    #[cfg(feature = "smoke")]
                    std::process::exit(1);
                    #[cfg(not(feature = "smoke"))]
                    {
                        *flow = ControlFlow::Exit;
                    }
                }
                Event::LoopDestroyed => {
                    shared.shutdown();
                    crate::movie::shutdown();
                }
                // Keep WebKit's timers and animation frames active during macOS smoke tests.
                #[cfg(any(target_os = "macos", not(feature = "smoke")))]
                Event::UserEvent(msg) if msg == "workspace-ready" => {
                    window.set_visible(true);
                    window.set_focus();
                }
                #[cfg(feature = "smoke")]
                Event::UserEvent(msg) => {
                    println!("{msg}");
                    if msg.starts_with("FAIL") {
                        shared.shutdown();
                        crate::movie::shutdown();
                        std::process::exit(1);
                    }
                    if msg == "OK" {
                        shared.shutdown();
                        crate::movie::shutdown();
                        *flow = ControlFlow::Exit;
                    }
                }
                _ => (),
            }
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn upload_append_releases_lock_on_every_outcome() {
            let shared = Shared::default();
            assert_eq!(
                shared.append_upload(1, 0, &[1, 2, 3, 4]).unwrap_err().0,
                422
            );
            assert!(shared.upload.try_lock().is_ok());

            *shared.upload.lock().unwrap() = Some(Upload {
                id: 7,
                mode: "dry".into(),
                rate: 44100,
                channels: 1,
                expected: 8,
                sequence: 0,
                bytes: Vec::with_capacity(8),
            });
            assert!(shared.take_upload(9).is_none());
            assert_eq!(
                shared.append_upload(9, 0, &[1, 2, 3, 4]).unwrap_err().0,
                409
            );
            assert!(shared.upload.try_lock().is_ok());

            assert!(shared.append_upload(7, 0, &[1, 2, 3, 4]).is_ok());
            assert!(shared.upload.try_lock().is_ok());
            assert_eq!(shared.upload.lock().unwrap().as_ref().unwrap().sequence, 1);

            assert_eq!(
                shared.append_upload(7, 9, &[5, 6, 7, 8]).unwrap_err().0,
                422
            );
            assert!(shared.upload.try_lock().is_ok());
            assert!(shared.upload.lock().unwrap().is_none());
        }
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn main() {
    if let Err(e) = desktop::run() {
        #[cfg(feature = "smoke")]
        eprintln!("Phonalyze: {e}");
        #[cfg(not(feature = "smoke"))]
        platform::startup_error(e.as_ref());
        std::process::exit(1);
    }
}
