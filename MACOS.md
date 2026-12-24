# Phonalyze for macOS

这个分支沿用上游 Web 界面和 Rust 音频引擎，通过 Tao、Wry 和系统 WKWebView 运行。当前打包脚本面向 Apple Silicon，应用声明的最低系统版本为 macOS 14，实际验证环境是 macOS 27.3。视频使用 WebKit 编码 H.264，音频使用系统 AudioToolbox 编码 AAC。

从本仓库的 1.4.1 Mac 版升级时，退出应用，将新版拖入“应用程序”替换旧版。保留应用标识和曲库格式，沿用已安装的模型。上游官方包使用不同的应用标识，曲库可能不互通。

## 使用

打开 `dist/Phonalyze.app`。点击导入或拖入音频文件。可以先选快速分离，也可以选择 AI 人声分离并按提示下载约 67 MB 的模型。音频在本机处理。首次使用实时测音或跟唱时需要允许麦克风访问。

- 模型位于 `~/Library/Application Support/Phonalyze/models/UVR-MDX-NET-Voc_FT.onnx`。模型不包含在 ZIP 中。也可以从[上游发布页](https://github.com/lululu0515/Phonalyze/releases/download/v1.0.0/UVR-MDX-NET-Voc_FT.onnx)下载同一权重。程序会在推理前校验文件。
- 曲库保存在本应用的 WebKit 存储中。导出默认写入 `~/Downloads/Phonalyze`，不可写时尝试 `~/Library/Application Support/Phonalyze/Exports`。
- 如果界面无法启动，可检查 `~/Library/Logs/Phonalyze/startup-error.log`。

## 构建与测试

安装 Apple Command Line Tools、近期稳定版 Rust 和 Node.js。在仓库根目录运行以下命令。

```sh
bash packaging/macos/release.sh
node --test tests/*.test.cjs
cargo test --locked --release
cargo clippy --locked --release --all-targets -- -D warnings
```

脚本下载并核验微软 ONNX Runtime 1.23.2，生成本地临时签名的应用、DMG、ZIP 和校验文件，不包含 Developer ID 签名或 Apple 公证。发布给其他用户前应另行签名、公证并核查模型分发条款。

运行桌面集成测试前先构建一次应用。测试使用临时 WebKit 存储和临时导出目录，窗口需保持可见，会播放合成音频。安装了模型时会同时验证 AI 分离。

```sh
mkdir -p target/release
cp dist/Phonalyze.app/Contents/Frameworks/libonnxruntime.dylib target/release/
cargo run --locked --release --features smoke --bin Phonalyze
```
