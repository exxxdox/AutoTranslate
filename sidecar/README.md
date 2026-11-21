# Windows 翻译进程

开发机用 `uv` 和 Windows x64 Python 3.12 构建。运行 `pwsh -NoProfile -File scripts/build-sidecar.ps1` 生成 `src-tauri/binaries/argos-worker-x86_64-pc-windows-msvc.exe`。安装包通过 Tauri 的外部二进制配置携带该进程，用户可以使用随包的 Python 运行时。开发机已有全部缓存时，构建可带 `-Offline`。

翻译进程接收应用模型根目录下的 `argos` 子目录作为第一个参数，标准输入输出使用 UTF-8 JSON Lines。输入包含 `id`、`language`、`text`，输出包含相同的 `id` 及 `text` 或 `error`。发送 `id` 为 `0` 且语言和文本为空的请求，可以检查首版三个翻译语向的模型是否就绪。Python 日志写到标准错误。

同一个可执行文件支持 `--prepare-models <模型根目录>`。可用 `--asr-model <模型文件名>` 指定 Base、Small 或 Large-v3 Turbo Q5，默认为 Base。联网模式按 [模型清单](model-sources.json) 获取所选权重和缺少的共享文件。语音权重的官方源不可访问时会尝试清单中的镜像。传入 `--from-directory <模型文件目录>` 可离线导入这些文件。两种方式都校验 SHA-256，已安装的其它识别档位保留。语音权重放在根目录，Argos 模型放在 `argos` 子目录。

## 模型来源与署名

- Whisper 三档多语言模型和 Silero VAD 使用模型清单所列的 whisper.cpp 官方权重。
- Argos 英译中包的说明文件注明其来源为 OPUS-MT，原模型使用 CC BY 4.0 许可，作者为 Jörg Tiedemann 和 Santhosh Thottingal。
- Argos 日译英和韩译英包的说明文件列出 OPUS、Wiktionary、Stanza 及训练数据署名。安装保留各包内的说明文件，商业分发前须逐项核对相关许可。

单元测试可用 `python -B -m unittest discover -s sidecar -v` 运行。
