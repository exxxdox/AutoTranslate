# 在 Windows 上构建和验证 AutoTranslate

## 构建环境

开发环境使用 Windows 11 x64、Rust MSVC 工具链、Visual Studio C++ Build Tools、Windows SDK、CMake、Node.js、pnpm 和 uv。构建语音识别后端还需要 [LunarG Vulkan SDK](https://vulkan.lunarg.com/sdk/home#windows)，当前终端的 `VULKAN_SDK` 应指向 SDK 安装目录。前端使用 WebView2。翻译进程构建使用 Windows x64 Python 3.12，安装包会携带 Python 运行时。

```powershell
pnpm install --frozen-lockfile
pwsh -NoProfile -File scripts/build-sidecar.ps1
pnpm tauri build --config src-tauri/tauri.bundle.json
```

NSIS 安装程序位于终端显示的 Cargo 输出目录下的 `release/bundle/nsis`，默认通常为 `tmp/v/release/bundle/nsis`。上述 Tauri 配置会将已生成的 Argos 可执行文件加入安装包。只发布一个 Windows x64 安装包，包含 CPU 和 Vulkan 两种识别后端。

## 本地调试

完成依赖安装并构建 Argos 工作进程后，在项目根目录运行 `pnpm tauri dev`。Tauri 会启动 Vite 和桌面程序，支持前端热更新和 Rust 重编译。若只看设置页布局，可运行 `pnpm dev`。

`pnpm tauri dev` 和 `pnpm tauri build` 会加载 Visual Studio x64 工具，并为 Whisper 的 Rust 绑定查找 `libclang.dll`。优先使用当前终端的 `LIBCLANG_PATH` 或现有 LLVM。没有可用的 DLL 时，通过 uv 把固定版本的构建依赖放在项目 `tmp/windows-tools`，该步骤首次可能需要网络。直接运行 `cargo test` 时，可手动把 `LIBCLANG_PATH` 指向已有 DLL 所在目录。

## Whisper GPU 加速

默认的 `pnpm tauri dev` 和安装包都包含 CPU 和 Vulkan。设置页的「语音识别加速」支持自动、CPU 和 GPU（Vulkan）。自动模式优先使用能初始化的 Vulkan GPU。系统 Vulkan 运行时或兼容驱动不可用，或者 GPU 推理报错时，会回退到 CPU。运行状态显示实际后端。VAD 和 Argos 文本翻译使用 CPU，已有模型目录可直接复用。安装包运行无需 Vulkan SDK。

开发和打包命令会在当前 Windows 登录会话中映射并复用一个空闲盘符，避免 Vulkan 着色器构建超出 MSVC 的路径长度限制。已设置 `CARGO_TARGET_DIR` 时使用给定路径，不创建映射。直接运行 Cargo 测试时，也可手动将它指向较短的绝对路径。

RTX 3070 Ti 真机测试已从 WASAPI 回环、Vulkan 转写和 Argos 翻译生成中文字幕。该样本中单次 GPU 转写约 25–117 毫秒，此数字只计转写推理。

## 准备模型

安装后打开设置，在停止翻译时可选择「语音识别模型」。旧设置和新安装默认使用低档，已下载的 Base 可直接使用。

| 档位 | 多语言识别模型 | 权重大小 |
| --- | --- | ---: |
| 低 | Whisper Base | 约 148 MB |
| 中 | Whisper Small | 约 488 MB |
| 高 | Whisper Large-v3 Turbo Q5 | 约 574 MB |

「下载所选模型」只下载当前档位和缺少的共享模型。三档使用同一个 VAD 和 Argos，已经下载的其它档位可在断网时切换。模型写到设置中选定的目录，默认是 `~/.config/AutoTranslate`，在 Windows 上即 `%USERPROFILE%\.config\AutoTranslate`。手动准备的目录应包含当前档位的权重、`ggml-silero-v6.2.0.bin` 和 `argos` 子目录。

网络环境无法访问某个官方模型源时，可将 [模型清单](../sidecar/model-sources.json) 列出的文件放入同一个目录，按 [翻译进程说明](../sidecar/README.md) 校验、导入，再在设置中选择准备好的模型根目录。安装、模型和 WebView2 就绪后，可断网启动、播放并翻译。

## 验证

设置页的实时翻译区域显示最近一段有效语音检测到的语言，以及当前可输出中文字幕的语种（中文、英语、日语、韩语）。检测到其他语言时仍会显示其名称。停止翻译、重新开始或音频流中断后，检测结果会清空。

设置页的「最近一条字幕耗时」来自实际播放。`pnpm tauri dev` 启动后，每条已投递的定稿也会在终端输出一行以 `[subtitle timing]` 开头的 JSON。`speechMs` 是 VAD 判为语音的总时长，`endToDispatchMs` 从收到最后一个判为语音的音频帧计到字幕事件投递，包含分段收尾、排队、识别和翻译。停止后面板保留最后一条结果。日志只包含耗时、会话号和片段编号。

```powershell
pnpm test
pnpm build
cargo test --locked --manifest-path src-tauri/Cargo.toml
python -B -m unittest discover -s sidecar -v
```

Rust 测试中的 `system_audio_reaches_chinese_subtitles` 会实际播放指定 WAV 并监听默认输出设备，默认跳过。执行前选择可正常播放的输出设备，设好 `AUTOTRANSLATE_SMOKE_MODELS`、`AUTOTRANSLATE_SMOKE_WORKER`、`AUTOTRANSLATE_SMOKE_WAV`，分别指向模型目录、翻译进程 EXE 和 whisper.cpp 的 `jfk.wav` 测试素材。运行 `cargo test --locked --manifest-path src-tauri/Cargo.toml system_audio_reaches_chinese_subtitles -- --ignored`。

设置 `AUTOTRANSLATE_SMOKE_ACCELERATION=gpu` 可用同一测试验证自动选中 Vulkan。设置 `AUTOTRANSLATE_SMOKE_ACCELERATION=fallback` 和 `VK_LOADER_DRIVERS_DISABLE=*` 可隐藏驱动，验证显式请求 Vulkan 时同一个程序回退到 CPU 并继续生成字幕。完成后清除两个测试环境变量。

可选环境变量 `AUTOTRANSLATE_SMOKE_MODEL` 接受 `low`、`medium` 或 `high`，用同一段系统音频验证每档从转写到中文字幕的链路。测试通过仅表明链路能运行，识别质量和延迟需用实际影视对白比较。

MVP 已通过默认输出设备回放英语样本到中文字幕的实测。当前浮层滚动显示最近三条定稿，新字幕从底部加入，停止或超时后清屏。NSIS 安装包已通过归档完整性校验，包含应用和 Argos 工作进程。

首版的 1–3 秒是普通对白定稿目标。在参考电脑上用实际影片验证字幕延迟、日语和韩语转译质量、拖动后的字幕恢复、耳机切换、多屏缩放与无边框全屏覆盖。
