# Windows 翻译进程

开发机用 `uv` 和 Windows x64 Python 3.12 构建。运行 `pwsh -NoProfile -File scripts/build-sidecar.ps1` 生成 `src-tauri/binaries/argos-worker-x86_64-pc-windows-msvc.exe`。安装包通过 Tauri 的外部二进制配置携带该进程，用户可以使用随包的 Python 运行时。开发机已有全部缓存时，构建可带 `-Offline`。

翻译进程接收应用模型根目录下的 `argos` 子目录作为第一个参数，标准输入输出使用 UTF-8 JSON Lines。翻译请求包含 `id`、`language`、`text` 和可选布尔值 `final`。工作进度携带实际路由 `passthrough`、`argos`、`hyMtVulkan` 或 `hyMt`。Vulkan 初始化期间进度带有 `ready: false`。终止响应包含相同的 `id` 及 `text`、`error` 或 `cancelled`。

中文和粤语直接进行繁简转换。显式 GPU 模式的外语草稿优先用 Hy-MT2 Vulkan，失败时用 Argos。自动和 CPU 模式的草稿均用 Argos。外语定稿用 Hy-MT2，GPU 模式优先用 Vulkan，后备为 CPU。首次使用 Hy-MT2 时校验共享权重并启动本地推理进程。定稿排队时，Rust 可发送 `{"cancel": id}` 提前结束指定 Vulkan 草稿。进程确认 llama.cpp 槽位空闲后回复取消。若槽位未及时释放，先终止 Vulkan 进程，本次会话的后续请求走 CPU。

发送 `id` 为 `0` 且语言和文本为空的请求，可检查工作进程是否就绪。自动和 CPU 模式会检查 Argos 英中枢纽路线。GPU 模式在实际需要 Argos 兜底时检查相关语言包。其他资源也在使用时校验。字幕支持 `zh`、`yue`、`en`、`ar`、`de`、`fr`、`es`、`pt`、`it`、`ko`、`ru`、`th`、`vi` 和 `ja`。其他语种返回 `unsupported_language`。Python 日志写到标准错误。

同一个可执行文件支持 `--prepare-models <模型根目录>`，`--asr-model` 可选 `low`、`medium` 或 `high`，默认低档。联网模式按 [模型清单](model-sources.json) 获取对应的 Qwen3-ASR 权重、音频投影器和缺少的共享文件，其中 Hy-MT2 权重由所有档位共用。传入 `--from-directory <模型文件目录>` 可离线导入。两种方式都校验 SHA-256，保留此前下载的档位。

设置页用 `--model-status <模型根目录>` 查询每组已安装文件数，下载时用 `--prepare-models <模型根目录> --model-group <组名>` 指定单组。组名包括 `vad`、`smartTurn`、`recognition`、`runtime`、`gpuRuntime`、`liveTranslation` 和 `finalTranslation`。

识别模式通过 `--qwen-asr <模型根目录>` 启动，使用与应用相同的档位和加速设置。工作进程启动已校验的本地 llama.cpp CPU 或 Vulkan 运行时，经回环接口接收生成 token，再将识别到的语言和迄今完整的转写作为 JSON Lines 返回给 Rust。检测到生成长度上限时，在剩余时间内扩大 token 预算重试一次。仍未完成时返回 `asr_truncated`，工作进程继续接收后续请求。旧 Whisper 文件不会被自动删除。

切段门控通过 `--smart-turn <模型根目录>` 启动。工作进程校验 `smart-turn-v3.2-cpu.onnx`，用 ONNX Runtime CPU 计算语句结束的概率。Rust 在普通静音门限或长段短停顿处询问一次。低于 0.5 时可延长到约 1.15 秒静音。模型缺失或推理失败时回退到相应的固定门限。

## 模型来源与署名

- Qwen3-ASR 的 GGUF 权重由 ggml-org 转换。模型采用 Apache 2.0 许可。Silero VAD 权重来自 whisper.cpp 项目。 [Qwen3-ASR](https://github.com/QwenLM/Qwen3-ASR) · [GGUF 权重](https://huggingface.co/ggml-org/Qwen3-ASR-0.6B-GGUF)
- Smart Turn v3.2 CPU 权重来自 Pipecat，采用 BSD 2-Clause 许可。`whisper_features.py` 改编自 Hugging Face Transformers 的 Whisper 特征提取（Apache 2.0），保留原始版权头。 [Smart Turn](https://huggingface.co/pipecat-ai/smart-turn-v3)
- Hy-MT2-1.8B-Q4_K_M 的 GGUF 权重由腾讯提供，采用 Apache 2.0 许可。 [Hy-MT2 GGUF 权重](https://huggingface.co/tencent/Hy-MT2-1.8B-GGUF)
- Argos 英译中包的说明文件注明其来源为 OPUS-MT，原模型使用 CC BY 4.0 许可，作者为 Jörg Tiedemann 和 Santhosh Thottingal。
- Argos 日译英和韩译英包的说明文件列出 OPUS、Wiktionary、Stanza 及训练数据署名。安装保留各包内的说明文件，商业分发前须逐项核对相关许可。

单元测试可用 `python -B -m unittest discover -s sidecar -v` 运行。
