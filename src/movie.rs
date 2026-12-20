//! Bounded MP4 output for the desktop WebView. Append encoded packets as they
//! arrive. Publish a file only after the complete index has been written.
use std::{
    fs::{self, File},
    io::{self, Seek, Write},
    path::PathBuf,
    sync::Mutex,
};

static ACTIVE: Mutex<Option<Movie>> = Mutex::new(None);
static LAST_EXPORT: Mutex<Option<PathBuf>> = Mutex::new(None);
const MAX_CHUNK: usize = 16 * 1024 * 1024;

struct Movie {
    id: u64,
    root: PathBuf,
    temp: PathBuf,
    file: Option<File>,
    stem: String,
    reserve: usize,
    written: usize,
    sequence: usize,
}

impl Drop for Movie {
    fn drop(&mut self) {
        self.file.take();
        let _ = fs::remove_file(&self.temp);
    }
}

impl Movie {
    fn begin(id: u64, root: PathBuf, stem: String, reserve: usize) -> io::Result<Self> {
        fs::create_dir_all(&root)?;
        let temp = root.join(format!(".phonalyze-{}-{id}.part", std::process::id()));
        let file = File::create_new(&temp)?;
        let mut job = Self {
            id,
            root,
            temp,
            file: Some(file),
            stem,
            reserve,
            written: 0,
            sequence: 0,
        };
        job.file
            .as_mut()
            .unwrap()
            .seek(io::SeekFrom::Start(reserve as u64))?;
        Ok(job)
    }

    fn append(&mut self, sequence: usize, data: &[u8]) -> Result<(), String> {
        if sequence != self.sequence
            || data.is_empty()
            || data.len() > MAX_CHUNK
            || self.reserve + self.written + data.len() > u32::MAX as usize
        {
            return Err("视频数据包不完整或超出大小限制".into());
        }
        self.file
            .as_mut()
            .unwrap()
            .write_all(data)
            .map_err(|e| format!("写入视频失败，检查磁盘空间。{e}"))?;
        self.written += data.len();
        self.sequence += 1;
        Ok(())
    }

    fn finish(mut self, sequence: usize, header: &[u8]) -> Result<String, String> {
        if sequence != self.sequence
            || self.written == 0
            || header.len() != self.reserve
            || header.get(4..8) != Some(b"ftyp")
            || !header.ends_with(b"mdat")
            || header[self.reserve - 8..self.reserve - 4]
                != ((self.written + 8) as u32).to_be_bytes()
        {
            return Err("视频索引与音视频数据不匹配".into());
        }
        let mut file = self.file.take().unwrap();
        file.rewind()
            .and_then(|_| file.write_all(header))
            .and_then(|_| file.sync_all())
            .map_err(|e| format!("保存视频索引失败。{e}"))?;
        drop(file);
        for i in 0..10000 {
            let suffix = if i == 0 {
                String::new()
            } else {
                format!(" ({i})")
            };
            let path = self
                .root
                .join(format!("Phonalyze - {}{suffix}.mp4", self.stem));
            // Hard linking is atomic and cannot overwrite existing exports.
            // Use exclusive creation on file systems without hard links.
            match fs::hard_link(&self.temp, &path) {
                Ok(()) => (),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(_) => {
                    let mut dst = match File::create_new(&path) {
                        Ok(f) => f,
                        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                        Err(e) => return Err(e.to_string()),
                    };
                    let copied = File::open(&self.temp)
                        .and_then(|mut src| io::copy(&mut src, &mut dst))
                        .and_then(|_| dst.sync_all());
                    if let Err(e) = copied {
                        drop(dst);
                        let _ = fs::remove_file(&path);
                        return Err(e.to_string());
                    }
                }
            }
            let saved = path.to_string_lossy().into_owned();
            *LAST_EXPORT.lock().unwrap() = Some(path);
            return Ok(saved);
        }
        Err("同名视频过多".into())
    }
}

pub fn shutdown() {
    ACTIVE.lock().unwrap().take();
}

// Only open the folder selected on the Rust side by a completed export.
// No executable, command-line options or path come from the WebView.
pub fn show_folder() -> Result<(), String> {
    let path = LAST_EXPORT
        .lock()
        .unwrap()
        .clone()
        .ok_or("还没有生成视频")?;
    let folder = path
        .parent()
        .filter(|p| p.is_dir())
        .ok_or("视频目录已移走")?;
    if cfg!(feature = "smoke") {
        return Ok(());
    }
    reveal_export(&path, folder)
        .map_err(|hr| format!("无法打开视频目录（0x{hr:08X}），请点击「复制路径」手动定位"))
}

#[cfg(target_os = "macos")]
fn reveal_export(path: &std::path::Path, folder: &std::path::Path) -> Result<(), i32> {
    let mut cmd = std::process::Command::new("/usr/bin/open");
    if path.is_file() {
        cmd.arg("-R").arg(path);
    } else {
        cmd.arg(folder);
    }
    let status = cmd.status().map_err(|e| e.raw_os_error().unwrap_or(-1))?;
    if status.success() {
        Ok(())
    } else {
        Err(status.code().unwrap_or(-1))
    }
}

#[cfg(windows)]
// Run on a fresh STA thread, outside the WebView callback. Let the Windows
// shell handle navigation without starting explorer.exe as an app child.
fn reveal_export(path: &std::path::Path, folder: &std::path::Path) -> Result<(), i32> {
    use std::{ffi::c_void, os::windows::ffi::OsStrExt, ptr::null_mut};
    #[link(name = "ole32")]
    extern "system" {
        fn CoInitializeEx(reserved: *mut c_void, flags: u32) -> i32;
        fn CoUninitialize();
        fn CoTaskMemFree(ptr: *mut c_void);
    }
    #[link(name = "shell32")]
    extern "system" {
        fn SHParseDisplayName(
            name: *const u16,
            ctx: *mut c_void,
            item: *mut *mut c_void,
            attrs: u32,
            out: *mut u32,
        ) -> i32;
        fn SHOpenFolderAndSelectItems(
            item: *const c_void,
            count: u32,
            children: *const *const c_void,
            flags: u32,
        ) -> i32;
        fn ShellExecuteW(
            hwnd: *mut c_void,
            verb: *const u16,
            file: *const u16,
            args: *const u16,
            cwd: *const u16,
            show: i32,
        ) -> isize;
    }
    let wide = |p: &std::path::Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let file = wide(path);
    let dir = wide(folder);
    // SAFETY: buffers stay alive through each synchronous call. Release the
    // shell PIDL and balance both S_OK and S_FALSE on this same thread.
    unsafe {
        let init = CoInitializeEx(null_mut(), 2 /* COINIT_APARTMENTTHREADED */);
        if init < 0 {
            return Err(init);
        }
        let mut item = null_mut();
        let mut hr = SHParseDisplayName(file.as_ptr(), null_mut(), &mut item, 0, null_mut());
        if hr >= 0 {
            // With zero children the absolute PIDL identifies the file to select.
            hr = SHOpenFolderAndSelectItems(item, 0, std::ptr::null(), 0);
            CoTaskMemFree(item);
        }
        // The video may have been renamed or moved after export.
        if hr < 0
            && ShellExecuteW(
                null_mut(),
                std::ptr::null(),
                dir.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
            ) > 32
        {
            hr = 0;
        }
        CoUninitialize();
        if hr < 0 {
            Err(hr)
        } else {
            Ok(())
        }
    }
}

pub fn request(
    id: u64,
    command: &str,
    n: usize,
    data: &[u8],
    roots: Vec<PathBuf>,
) -> Result<String, String> {
    let mut active = ACTIVE.lock().unwrap();
    if id == 0 {
        return Err("无效的视频任务".into());
    }
    if command == "begin" {
        if active.is_some() {
            return Err("已有视频正在生成".into());
        }
        if !(4096..=32 * 1024 * 1024).contains(&n) || data.len() > 1024 {
            return Err("视频参数无效".into());
        }
        let name = std::str::from_utf8(data).map_err(|_| "无效的文件名")?;
        let stem = crate::desktop::export_stem(name);
        let mut errors = Vec::new();
        for root in roots.into_iter().filter(|p| p.is_absolute()) {
            match Movie::begin(id, root.clone(), stem.clone(), n) {
                Ok(job) => {
                    *active = Some(job);
                    return Ok(String::new());
                }
                Err(e) => errors.push(format!("{}（{}）", root.display(), e)),
            }
        }
        return Err(format!("没有可写的导出目录。{}", errors.join("、")));
    }
    if active.as_ref().map(|job| job.id) != Some(id) {
        return Err("视频任务已结束".into());
    }
    let mut job = active.take().unwrap();
    match command {
        "append" => {
            job.append(n, data)?;
            *active = Some(job);
            Ok(String::new())
        }
        "finish" => job.finish(n, data),
        "cancel" => Ok(String::new()),
        _ => Err("无效的视频操作".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "opens the system file manager for a local exported video"]
    fn reveal_existing_video() {
        let path = PathBuf::from(std::env::var_os("PHONALYZE_TEST_VIDEO").unwrap());
        assert!(path.is_file());
        reveal_export(&path, path.parent().unwrap()).unwrap();
    }
    #[test]
    fn interrupted_and_duplicate_video_exports() {
        let root = std::env::temp_dir().join(format!("phonalyze-mux-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let run = |id, cmd, n, body: &[u8]| request(id, cmd, n, body, vec![root.clone()]);
        let begin = |id| run(id, "begin", 4096, b"../test").unwrap();
        begin(1);
        assert!(run(2, "cancel", 0, &[]).is_err());
        assert!(run(2, "begin", 4096, b"other").is_err());
        assert!(run(1, "append", 2, b"order").is_err());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
        begin(3);
        run(3, "append", 0, b"test").unwrap();
        run(3, "cancel", 0, &[]).unwrap();
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
        let mut header = [0u8; 4096];
        header[4..8].copy_from_slice(b"ftyp");
        header[4092..].copy_from_slice(b"mdat");
        begin(4);
        run(4, "append", 0, b"test").unwrap();
        assert!(run(4, "finish", 1, &header).is_err());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
        header[4088..4092].copy_from_slice(&12u32.to_be_bytes());
        for id in 5..7 {
            begin(id);
            run(id, "append", 0, b"te").unwrap();
            run(id, "append", 1, b"st").unwrap();
            let path = PathBuf::from(run(id, "finish", 2, &header).unwrap());
            assert_eq!(path.parent().unwrap(), root);
            let bytes = fs::read(path).unwrap();
            assert_eq!(&bytes[..4096], &header);
            assert_eq!(&bytes[4096..], b"test");
        }
        assert_eq!(fs::read_dir(&root).unwrap().count(), 2);
        for entry in fs::read_dir(&root).unwrap() {
            fs::remove_file(entry.unwrap().path()).unwrap();
        }
        fs::remove_dir(root).unwrap();
    }
}
