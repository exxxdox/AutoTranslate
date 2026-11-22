# 在 Windows 上构建和验证 AutoTranslate

## 构建环境

开发环境使用 Windows 11 x64、Rust MSVC 工具链、Visual Studio C++ Build Tools、Windows SDK、CMake、Node.js、pnpm 和 uv。前端使用 WebView2。工作进程构建使用 Windows x64 Python 3.12，安装包会携带 Python 运行时。

```powershell
pnpm install --frozen-lockfile
pwsh -NoProfile -File scripts/build-sidecar.ps1
pnpm tauri build --config src-tauri/tauri.bundle.json
```

NSIS 安装程序位于 `src-tauri/target/release/bundle/nsis`。上述 Tauri 配置会将 Python 工作进程加入同一个 Windows x64 安装包，负责 Argos 草稿翻译，并管理 Qwen3-ASR 和 Hy-MT2。

## 本地调试

完成依赖安装并构建 Argos 工作进程后，在项目根目录运行 `pnpm tauri dev`。Tauri 会启动 Vite 和桌面程序，支持前端热更新和 Rust 重编译。若只看设置页布局，可运行 `pnpm dev`。

`pnpm tauri dev` 和 `pnpm tauri build` 会加载 Visual Studio x64 工具，并为 VAD 的 Rust 绑定查找 `libclang.dll`。优先使用当前终端的 `LIBCLANG_PATH` 或现有 LLVM。没有可用的 DLL 时，通过 uv 把固定版本的构建依赖放在项目 `tmp/windows-tools`，该步骤首次可能需要网络。直接运行 `cargo test` 时，可手动把 `LIBCLANG_PATH` 指向已有 DLL 所在目录。

## 推理加速

默认的 `pnpm tauri dev` 和安装包共用 llama.cpp 的 CPU/Vulkan 运行时。自动模式优先用 Vulkan 转写，Hy-MT2 定稿翻译使用 CPU。显式选择 GPU 时，转写和 Hy-MT2 都尝试使用 Vulkan。VAD 和 Argos 草稿使用 CPU。运行状态显示实际的转写后端。预编译运行时无需 Vulkan SDK。

## 准备模型

安装后打开设置，在停止翻译时选择「Qwen3-ASR 识别模型」。保留原来的档位设置，默认低档。升级后的首次使用需下载对应 Qwen3-ASR 权重与运行时。

| 档位 | 多语言识别模型 | 权重大小 |
| --- | --- | ---: |
| 低 | Qwen3-ASR 0.6B Q8 | 约 1.02 GB |
| 中 | Qwen3-ASR 0.6B BF16 | 约 1.89 GB |
| 高 | Qwen3-ASR 1.7B Q8 | 约 2.52 GB |

「本地模型」分别提供 Silero VAD、所选档位的 Qwen3-ASR 权重和音频投影器、CPU 运行时、可选的 Vulkan 运行时、Argos 实时翻译语言包和 Hy-MT2 定稿翻译模型的下载入口。每项独立显示安装状态、当前文件和下载进度，失败后可在该项重试。外语定稿使用 Hy-MT2 直接译成简体中文，约 1.13 GB 的权重由所有档位共用，首次外语定稿时加载。备齐 CPU 运行时即可使用 CPU 推理。已下载的其他识别档位可离线切换。模型写入 `~/.config/auto-translate`，在 Windows 上即 `%USERPROFILE%\.config\auto-translate`。

网络环境无法访问某个官方模型源时，可将 [模型清单](../sidecar/model-sources.json) 列出的文件放入同一个目录，按 [翻译进程说明](../sidecar/README.md) 校验并导入到设置显示的模型目录。安装、模型和 WebView2 就绪后，可断网启动、播放并翻译。

停止字幕后，可在「本地模型」中选择「清理未使用模型」，查看文件名和大小并确认删除。清理会移除其他识别档位的权重和音频投影器。推理加速设为 CPU 时，还可以清理 Vulkan 运行时。当前档位、Silero VAD、CPU 运行时和翻译模型会保留。

## 验证

设置页顶部的「实时翻译」显示运行状态、最近检测到的语音语言和资源占用。展开「支持的语言」可查看当前能输出中文字幕的 14 个语种，包括中文、粤语、英语、阿拉伯语、德语、法语、西班牙语、葡萄牙语、意大利语、韩语、俄语、泰语、越南语和日语。检测到其他语言时会显示其名称和不支持字幕的提示。停止翻译、重新开始或音频流中断后，检测结果会清空。

在「字幕样式」中调整字号、背景不透明度或垂直位置时，预览会即时更新。

识别和翻译各可排队 16 个任务。定稿按原顺序优先处理，积压时草稿先让位。悬浮窗通常保留最近 3 条字幕，队列积压时最多保留 6 条，清屏后恢复。若某个队列的 16 个位置均为定稿，持续积压仍会淘汰最早的待处理定稿。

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

测试其他语种时，可用 `AUTOTRANSLATE_SMOKE_LANGUAGE` 指定语种代码，并用 `AUTOTRANSLATE_SMOKE_TEXT` 指定预期译文中的一段文字。输入音频需为 16 kHz 单声道 16 位 PCM WAV。

浮层滚动显示最近三条字幕，新字幕从底部加入。同一语段的临时译文会随着 Qwen3-ASR 修订更新原有行，收尾后定稿。停止或超时后清屏。

首版的 1–3 秒是普通对白定稿目标。在参考电脑上用实际影片验证字幕延迟、日语和韩语转译质量、拖动后的字幕恢复、耳机切换、多屏缩放与无边框全屏覆盖。
