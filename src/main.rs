#![cfg_attr(all(windows, not(feature = "smoke")), windows_subsystem = "windows")]

#[cfg(not(any(windows, target_os = "macos")))]
fn main() {
    eprintln!(
        "The desktop UI currently targets Windows and macOS. Run cargo test --lib to test the DSP engine."
    );
}

#[cfg(any(windows, target_os = "macos"))]
mod movie;

#[cfg(target_os = "macos")]
mod mac_menu;

#[cfg(any(windows, target_os = "macos"))]
mod desktop {
    use std::{
        env,
        path::PathBuf,
        sync::{
            atomic::{AtomicBool, AtomicU32, Ordering},
            Arc, Mutex,
        },
        thread,
    };
    use tao::{
        dpi::LogicalSize,
        event::{Event, WindowEvent},
        event_loop::{ControlFlow, EventLoopBuilder},
        window::{Theme, WindowBuilder},
    };
    #[cfg(windows)]
    use tao::{
        platform::windows::{IconExtWindows, WindowBuilderExtWindows},
        window::Icon,
    };
    #[cfg(windows)]
    use wry::WebViewBuilderExtWindows;
    use wry::{
        http::{Request, Response},
        RequestAsyncResponder, WebContext, WebViewBuilder,
    };
    const PAGE: &str = include_str!("../Phonalyze.html");
    const ORIGIN: &str = "https://phonalyze.localhost/";

    struct Job {
        id: u64,
        done: AtomicU32,
        cancelled: AtomicBool,
    }
    type Active = Arc<Mutex<Option<Arc<Job>>>>;

    fn reply(
        res: RequestAsyncResponder,
        status: u16,
        content_type: &str,
        data: impl Into<Vec<u8>>,
    ) {
        let resp=Response::builder().status(status)
        .header("Content-Type",content_type).header("Cache-Control","no-store")
        .header("X-Content-Type-Options","nosniff")
        .header("Content-Security-Policy","default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; worker-src blob:; connect-src 'self'; img-src data: blob:; media-src blob:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'")
        .body(data.into()).unwrap();
        res.respond(resp);
    }
    pub(crate) fn export_stem(stem: &str) -> String {
        let stem: String = stem
            .chars()
            .filter(|c| !c.is_control() && !r#"<>:"/\|?*"#.contains(*c))
            .take(90)
            .collect();
        stem.trim_matches([' ', '.']).to_owned()
    }
    fn export_roots(home: &std::path::Path) -> Vec<PathBuf> {
        let mut roots = Vec::new();
        if cfg!(feature = "smoke") {
            // A regular file cannot be used as a directory. Exercise fallback on every export.
            roots.push(env::current_exe().unwrap().join("Exports"));
            roots.push(env::temp_dir().join(format!("Phonalyze-test-{}", std::process::id())));
        } else {
            #[cfg(target_os = "macos")]
            {
                if let Some(user) = env::var_os("HOME") {
                    roots.push(PathBuf::from(user).join("Downloads/Phonalyze"));
                }
                roots.push(home.join("Exports"));
            }
            #[cfg(windows)]
            {
                if home.join("portable.ini").is_file() {
                    roots.push(home.join("Exports"));
                }
                if let Some(dir) = env::var_os("USERPROFILE") {
                    roots.push(PathBuf::from(dir).join("Downloads/Phonalyze"));
                }
                if let Some(dir) = env::var_os("LOCALAPPDATA") {
                    roots.push(PathBuf::from(dir).join("Phonalyze/Exports"));
                }
            }
        }
        roots
    }
    fn save_export(req: Request<Vec<u8>>, home: &std::path::Path) -> Result<String, String> {
        let bytes = req.into_body();
        let index = bytes
            .iter()
            .take(1024)
            .position(|&x| x == 0)
            .ok_or("导出数据不完整")?;
        let (header, data) = (&bytes[..index], &bytes[index + 1..]);
        let filename = std::str::from_utf8(header).map_err(|_| "文件名无效")?;
        let (stem, ext) = filename.rsplit_once('.').ok_or("缺少文件格式")?;
        if !matches!(ext, "csv" | "wav" | "zip" | "png" | "mid" | "lrc") || data.is_empty() {
            return Err("无效的导出格式".into());
        }
        let stem = export_stem(stem);
        let roots = export_roots(home);
        let mut errors = Vec::new();
        for root in roots.into_iter().filter(|p| p.is_absolute()) {
            match write_export(&root, &stem, ext, data) {
                Ok(path) => return Ok(path),
                Err(e) => errors.push(format!("{}（{}）", root.display(), e)),
            }
        }
        Err(format!("没有可写的导出目录。{}", errors.join("、")))
    }

    fn write_export(
        root: &std::path::Path,
        stem: &str,
        ext: &str,
        data: &[u8],
    ) -> std::io::Result<String> {
        use std::{fs, io::Write};
        fs::create_dir_all(root)?;
        for i in 0..10000 {
            let suffix = if i == 0 {
                String::new()
            } else {
                format!(" ({i})")
            };
            let path = root.join(format!("Phonalyze - {stem}{suffix}.{ext}"));
            let mut f = match fs::File::create_new(&path) {
                Ok(file) => file,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            };
            if let Err(e) = f.write_all(data).and_then(|_| f.sync_all()) {
                drop(f);
                let _ = fs::remove_file(&path);
                return Err(e);
            }
            return Ok(path.to_string_lossy().into_owned());
        }
        Err(std::io::Error::other("同名文件过多"))
    }
    fn handle(req: Request<Vec<u8>>, resp: RequestAsyncResponder, active: Active, home: PathBuf) {
        let path = req.uri().path();
        let plain = "text/plain; charset=utf-8";
        if path == "/" && req.method() == "GET" {
            return reply(resp, 200, "text/html; charset=utf-8", PAGE);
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
            Some("movie") if req.method() == "POST" && parts.len() == 6 => {
                let cmd = parts[4].to_owned();
                let n = parts[5].parse().unwrap_or(usize::MAX);
                let data = req.into_body();
                thread::spawn(move || {
                    match crate::movie::request(id, &cmd, n, &data, export_roots(&home)) {
                        Ok(path) => reply(resp, 200, plain, path),
                        Err(e) => reply(resp, 422, plain, e),
                    }
                });
            }
            #[cfg(feature = "smoke")]
            Some("video-test") if req.method() == "GET" => {
                if let Some(file) = env::var_os("PHONALYZE_VIDEO_TEST") {
                    if let Ok(data) = std::fs::read(file) {
                        return reply(resp, 200, "audio/mpeg", data);
                    }
                }
                reply(resp, 404, plain, "No test audio")
            }
            Some("export") if req.method() == "POST" => {
                thread::spawn(move || match save_export(req, &home) {
                    Ok(path) => reply(resp, 200, plain, path),
                    Err(err) => reply(resp, 422, plain, err),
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
                let state = active.lock().unwrap();
                if let Some(job) = state.as_ref().filter(|job| job.id == id) {
                    if parts[2] == "cancel" {
                        job.cancelled.store(true, Ordering::Relaxed);
                    }
                    reply(
                        resp,
                        200,
                        plain,
                        job.done.load(Ordering::Relaxed).to_string(),
                    )
                } else {
                    reply(resp, 200, plain, "0")
                }
            }
            Some("analyze") if parts.len() == 7 && id != 0 && req.method() == "POST" => {
                let job = Arc::new(Job {
                    id,
                    done: AtomicU32::new(0),
                    cancelled: AtomicBool::new(false),
                });
                {
                    let mut state = active.lock().unwrap();
                    if state.is_some() {
                        return reply(resp, 409, plain, "已有分析任务运行中");
                    }
                    *state = Some(job.clone());
                }
                let mode = parts[4].to_owned();
                let rate = parts[5].parse().unwrap_or(0);
                let channels = parts[6].parse().unwrap_or(0);
                let body = req.into_body();
                thread::spawn(move || {
                    let output = std::panic::catch_unwind(|| {
                        phonalyze::process(&home, &mode, rate, channels, body, &mut |v| {
                            job.done.store((v * 1000.) as u32, Ordering::Relaxed);
                            !job.cancelled.load(Ordering::Relaxed)
                        })
                    })
                    .unwrap_or_else(|_| {
                        Err("本地分析引擎异常，请检查运行库或切换到快速分离".to_string())
                    });
                    active.lock().unwrap().take();
                    match output {
                        Ok(data) => reply(resp, 200, "application/octet-stream", data),
                        Err(e) => reply(resp, 422, plain, e),
                    }
                });
            }
            _ => reply(resp, 404, plain, "Not found"),
        }
    }
    pub fn run() -> Result<(), Box<dyn std::error::Error>> {
        #[cfg(windows)]
        let (home, mut context) = {
            let home = env::current_exe()?.parent().unwrap().to_owned();
            let data = PathBuf::from(
                env::var_os("LOCALAPPDATA").unwrap_or_else(|| env::temp_dir().into_os_string()),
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
                env::set_var("TEMP", &temp);
                env::set_var("TMP", &temp);
            }
            let profile = if cfg!(feature = "smoke") {
                env::temp_dir().join(format!("Phonalyze-test-{}", std::process::id()))
            } else if portable {
                home.join("UserData")
            } else {
                data.join("WebView")
            };
            (home, WebContext::new(Some(profile)))
        };
        #[cfg(target_os = "macos")]
        let home = {
            let user = env::var_os("HOME").ok_or("无法定位用户目录")?;
            #[cfg(feature = "smoke")]
            let root = env::var_os("PHONALYZE_TEST_HOME").unwrap_or(user);
            #[cfg(not(feature = "smoke"))]
            let root = user;
            PathBuf::from(root).join("Library/Application Support/Phonalyze")
        };
        #[cfg(target_os = "macos")]
        let mut context = WebContext::new(None);
        let threads = thread::available_parallelism()
            .map_or(2, usize::from)
            .saturating_sub(1)
            .clamp(1, 8);
        let _ = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build_global();
        let event_loop = EventLoopBuilder::<String>::with_user_event().build();
        #[cfg(windows)]
        let icon = Icon::from_resource(1, None).ok();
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
        let window = WindowBuilder::new()
            .with_title("Phonalyze  ·  音高工作台")
            .with_theme(Some(Theme::Dark));
        #[cfg(windows)]
        let window = window
            .with_window_icon(icon.clone())
            .with_taskbar_icon(icon);
        let window = window
            .with_inner_size(initial)
            .with_min_inner_size(minimum)
            .with_visible(cfg!(all(target_os = "macos", feature = "smoke")))
            .build(&event_loop)?;
        #[cfg(target_os = "macos")]
        crate::mac_menu::install();
        let state: Active = Default::default();
        let init = format!(
            "window.phonalyzeDesktop=Object.freeze({{version:'{}',mdx:{},threads:{},localDemo:{},macOS:{}}});",
            env!("CARGO_PKG_VERSION"),
            phonalyze::mdx::available(&home),
            threads,cfg!(local_demo),cfg!(target_os="macos")
        );
        let builder = WebViewBuilder::new_with_web_context(&mut context);
        // Keep the metronome and offline video jobs running when the window is covered.
        #[cfg(target_os = "macos")]
        let builder = builder.with_background_throttling(wry::BackgroundThrottlingPolicy::Disabled);
        #[cfg(windows)]
        let builder = builder.with_https_scheme(true);
        #[cfg(all(feature = "smoke", target_os = "macos"))]
        let builder = builder.with_incognito(true);
        let builder = builder
            .with_background_color((16, 17, 22, 255))
            .with_initialization_script(init)
            .with_url("phonalyze://localhost/")
            .with_navigation_handler(|url| url == ORIGIN || url == "phonalyze://localhost/")
            .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
            .with_autoplay(true)
            .with_asynchronous_custom_protocol("phonalyze".into(), move |_, req, resp| {
                handle(req, resp, state.clone(), home.clone())
            });
        #[cfg(feature = "smoke")]
        let builder = {
            let proxy = event_loop.create_proxy();
            let timer = proxy.clone();
            let song = env::var_os("PHONALYZE_VIDEO_TEST").map(PathBuf::from);
            let timeout = if song.is_some() { 7200 } else { 300 };
            let name = song
                .as_deref()
                .and_then(|p| p.file_name())
                .map(|p| p.to_string_lossy());
            let clip = env::var("PHONALYZE_VIDEO_CLIP")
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
                    super::startup_error(&std::io::Error::other(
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
                    crate::movie::shutdown();
                    *flow = ControlFlow::Exit
                }
                #[cfg(not(feature = "smoke"))]
                Event::UserEvent(msg) if msg == "workspace-ready" => {
                    window.set_visible(true);
                    window.set_focus();
                }
                #[cfg(feature = "smoke")]
                Event::UserEvent(msg) => {
                    println!("{msg}");
                    if msg.starts_with("FAIL") {
                        std::process::exit(1);
                    }
                    if msg == "OK" {
                        *flow = ControlFlow::Exit;
                    }
                }
                _ => (),
            }
        })
    }
}
#[cfg(all(windows, not(feature = "smoke")))]
fn startup_error(error: &dyn std::error::Error) {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::fs::write(
            exe.with_file_name("startup-error.log"),
            format!("{error:?}"),
        );
    }
    #[link(name = "user32")]
    extern "system" {
        fn MessageBoxW(
            owner: *mut std::ffi::c_void,
            text: *const u16,
            caption: *const u16,
            style: u32,
        ) -> i32;
    }
    const MB_ICONERROR: u32 = 0x10;
    let message = format!(
        "请检查 Microsoft Edge WebView2 运行时是否已安装，必要时修复或重新安装后重试。\n\n{error}"
    );
    let text: Vec<_> = message.encode_utf16().chain([0]).collect();
    let title: Vec<_> = "Phonalyze 无法启动".encode_utf16().chain([0]).collect();
    // SAFETY: Both UTF-16 buffers are NUL-terminated and remain alive
    // through this synchronous call. A parentless message box is valid.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_ICONERROR,
        );
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn main() {
    if let Err(e) = desktop::run() {
        #[cfg(feature = "smoke")]
        eprintln!("Phonalyze: {e}");
        #[cfg(not(feature = "smoke"))]
        startup_error(e.as_ref());
        std::process::exit(1);
    }
}

#[cfg(all(target_os = "macos", not(feature = "smoke")))]
fn startup_error(error: &dyn std::error::Error) {
    eprintln!("Phonalyze: {error}");
    if let Some(home) = std::env::var_os("HOME") {
        let _ = std::fs::write(
            std::path::PathBuf::from(home).join("Library/Logs/Phonalyze.log"),
            error.to_string(),
        );
    }
}
