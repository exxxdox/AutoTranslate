# 在 Windows 上构建和验证 AutoTranslate

## 构建环境

开发环境使用 Windows 11 x64、Rust MSVC 工具链、Visual Studio C++ Build Tools、Windows SDK、CMake、Node.js、pnpm 和 uv。前端使用 WebView2。工作进程构建使用 Windows x64 Python 3.12，安装包会携带 Python 运行时。

```powershell
pnpm install --frozen-lockfile
mise run build
```

一次构建生成两种 Windows x64 产物，均包含 Python 工作进程及其运行时。

- 安装版位于 `src-tauri/target/release/bundle/nsis/AutoTranslate_<版本>_x64-setup.exe`。运行安装程序后打开应用。
- 绿色版位于 `src-tauri/target/release/bundle/portable/AutoTranslate_<版本>_x64-portable.zip`。解压全部文件后运行 `auto-translate.exe`。程序目录自带所需的 Visual C++ 运行库，系统需已安装 Microsoft Edge WebView2 Runtime。设置和模型与安装版共用 `%USERPROFILE%\.config\auto-translate`。

## 本地调试

完成依赖安装并构建 Argos 工作进程后，在项目根目录运行 `pnpm tauri dev`。Tauri 会启动 Vite 和桌面程序，支持前端热更新和 Rust 重编译。若只看设置页布局，可运行 `pnpm dev`。

`pnpm tauri dev` 和 `pnpm tauri build` 会加载 Visual Studio x64 工具。VAD 的 Rust 绑定在构建时需要 `libclang.dll`，由 `mise install` 安装的 `conda:libclang` 提供，构建脚本会自动在 PATH 中找到它。如需改用其他 LLVM，可把 `LIBCLANG_PATH` 指向对应的 DLL 目录。

## 推理加速

默认的 `pnpm tauri dev` 和安装包共用 llama.cpp 的 CPU/Vulkan 运行时。自动模式优先用 Vulkan 转写，草稿用 Argos CPU，定稿用 Hy-MT2 CPU。显式选择 GPU 时，转写与 Hy-MT2 草稿、定稿都优先尝试 Vulkan。草稿的后备是 Argos CPU，定稿的后备是 Hy-MT2 CPU。运行状态显示转写后端，链路看板显示实际翻译路线。预编译运行时无需 Vulkan SDK。

## 准备模型

安装后打开设置，在停止翻译时选择「Qwen3-ASR 识别模型」。保留原来的档位设置，默认低档。升级后的首次使用需下载对应 Qwen3-ASR 权重与运行时。

| 档位 | 多语言识别模型 | 权重大小 |
| --- | --- | ---: |
| 低 | Qwen3-ASR 0.6B Q8 | 约 1.02 GB |
| 中 | Qwen3-ASR 0.6B BF16 | 约 1.89 GB |
| 高 | Qwen3-ASR 1.7B Q8 | 约 2.52 GB |

「本地模型」分别提供 Silero VAD、所选档位的 Qwen3-ASR 权重和音频投影器、CPU 与 Vulkan 运行时、Argos CPU 语言包和 Hy-MT2 的下载入口。每项独立显示安装状态和下载进度，失败后可重试。GPU 草稿需要 Vulkan 运行时及 Hy-MT2，设置页会显示缺少的文件。Hy-MT2 的约 1.13 GB 权重供 GPU 草稿和定稿共用，首次使用时加载。Argos 语言包供自动、CPU 模式和 GPU 兜底使用。模型写入 `~/.config/auto-translate`，在 Windows 上即 `%USERPROFILE%\.config\auto-translate`。

网络环境无法访问某个官方模型源时，可将 [模型清单](../sidecar/model-sources.json) 列出的文件放入同一个目录，按 [翻译进程说明](../sidecar/README.md) 校验并导入到设置显示的模型目录。安装、模型和 WebView2 就绪后，可断网启动、播放并翻译。

如果已安装的 Argos 草稿语言包损坏，可在对应组点击「校验和修复」。应用会重新下载并校验语言包，再替换已有文件。

停止字幕后，可在「本地模型」中选择「清理未使用模型」，查看文件名和大小并确认删除。清理会移除其他识别档位的权重和音频投影器。推理加速设为 CPU 时，还可以清理 Vulkan 运行时。当前档位、Silero VAD、CPU 运行时和翻译模型会保留。

## 验证

设置页顶部的「实时翻译」显示运行状态、最近检测到的语音语言和资源占用。展开「支持的语言」可查看当前能输出中文字幕的 14 个语种，包括中文、粤语、英语、阿拉伯语、德语、法语、西班牙语、葡萄牙语、意大利语、韩语、俄语、泰语、越南语和日语。检测到其他语言时会显示其名称和不支持字幕的提示。停止翻译、重新开始或音频流中断后，检测结果会清空。

在「字幕样式」中调整字号、背景不透明度或垂直位置时，预览会即时更新。

识别和翻译各可排队 16 个任务。采集或翻译积压时会暂停新的草稿识别，定稿优先处理。若某个队列的 16 个位置均为定稿，持续积压仍会淘汰最早的待处理定稿。链路看板会分别显示采集丢失的时长和识别、翻译队列丢失的定稿数。

设置页的「最近一条字幕耗时」来自实际播放。`pnpm tauri dev` 启动后，每条已投递的定稿也会在终端输出一行以 `[subtitle timing]` 开头的 JSON。`speechMs` 是 VAD 判为语音的总时长，`endToDispatchMs` 从收到最后一个判为语音的音频帧计到字幕事件投递，包含分段收尾、排队、识别和翻译。停止后面板保留最后一条结果。日志只包含耗时、会话号和片段编号。

```powershell
pnpm test
pnpm build
cargo test --locked --manifest-path src-tauri/Cargo.toml
python -B -m unittest discover -s sidecar -v
```

Rust 测试中的 `system_audio_reaches_chinese_subtitles` 会实际播放指定 WAV 并监听默认输出设备，默认跳过。执行前选择可正常播放的输出设备，设好 `AUTOTRANSLATE_SMOKE_MODELS`、`AUTOTRANSLATE_SMOKE_WORKER`、`AUTOTRANSLATE_SMOKE_WAV`，分别指向模型目录、翻译进程 EXE 和 whisper.cpp 的 `jfk.wav` 测试素材。运行 `cargo test --locked --manifest-path src-tauri/Cargo.toml system_audio_reaches_chinese_subtitles -- --ignored`。

如果默认输出设备正在播放其他音频，可把 `AUTOTRANSLATE_SMOKE_DEVICE` 设为设置页显示的备用输出设备全名。测试会在同一个设备上播放和采集。

设置 `AUTOTRANSLATE_SMOKE_ACCELERATION=gpu` 可验证自动选中 Vulkan 转写及 Argos 草稿。设为 `gpu-drafts` 可验证显式 GPU 模式的转写和草稿都使用 Vulkan。设为 `fallback` 并用 `VK_LOADER_DRIVERS_DISABLE=*` 隐藏驱动，可验证显式 GPU 模式回退到 CPU 后继续生成字幕。完成后清除测试环境变量。

可选环境变量 `AUTOTRANSLATE_SMOKE_MODEL` 接受 `low`、`medium` 或 `high`，用同一段系统音频验证每档从转写到中文字幕的链路。测试通过仅表明链路能运行，识别质量和延迟需用实际影视对白比较。

测试其他语种时，可用 `AUTOTRANSLATE_SMOKE_LANGUAGE` 指定语种代码，并用 `AUTOTRANSLATE_SMOKE_TEXT` 指定预期译文中的一段文字。输入音频需为 16 kHz 单声道 16 位 PCM WAV。

浮层滚动显示最近三组字幕，积压时最多六组，新字幕从底部加入。草稿随转写结果原位更新。定稿后，同一个识别窗口中的多句译文可以分行显示。停止或超时后清屏。

首版的 1–3 秒是普通对白定稿目标。在参考电脑上用实际影片验证字幕延迟、日语和韩语转译质量、拖动后的字幕恢复、耳机切换、多屏缩放与无边框全屏覆盖。
