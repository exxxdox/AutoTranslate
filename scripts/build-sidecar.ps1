param([switch]$Offline)

$ErrorActionPreference = 'Stop'
$projectRoot = Split-Path -Parent $PSScriptRoot
Push-Location -LiteralPath $projectRoot
try {
    $env:UV_CACHE_DIR = Join-Path $projectRoot 'tmp/uv-argos-cache'
    $env:PYINSTALLER_CONFIG_DIR = Join-Path $projectRoot 'tmp/pyinstaller-cache'
    # The pinned upstream setup.py reads its README using the default encoding.
    $env:PYTHONUTF8 = '1'
    $uvOptions = @()
    if ($Offline) { $uvOptions = @('--offline') }

    $sidecarPython = 'tmp/argos-venv/Scripts/python.exe'
    if (-not (Test-Path -LiteralPath $sidecarPython)) {
        uv @uvOptions venv --python 3.12 tmp/argos-venv
        if ($LASTEXITCODE -ne 0) { throw 'Could not create the Argos build environment.' }
    }
    & $sidecarPython -c 'import sys; sys.exit(sys.maxsize <= 2**32 or sys.version_info[:2] != (3, 12))'
    if ($LASTEXITCODE -ne 0) { throw 'The sidecar requires Windows x64 Python 3.12.' }
    uv @uvOptions pip sync --python $sidecarPython sidecar/requirements.lock
    if ($LASTEXITCODE -ne 0) { throw 'Could not install the locked Argos build dependencies.' }

    New-Item -ItemType Directory -Force 'src-tauri/binaries', 'tmp/argos-build' | Out-Null
    $modelsManifest = Join-Path $projectRoot 'sidecar/model-sources.json'
    # SentencePiece needs its DLL copies before NumPy has initialized its own loader path.
    $sentencePieceDlls = Join-Path $projectRoot 'tmp/argos-venv/Lib/site-packages/sentencepiece.libs/*.dll'
    & $sidecarPython -m PyInstaller --noconfirm --onefile `
        --name argos-worker-x86_64-pc-windows-msvc `
        --specpath tmp/argos-build --workpath tmp/argos-build/work --distpath src-tauri/binaries `
        --add-data "${modelsManifest}:." --add-binary "${sentencePieceDlls}:sentencepiece.libs" `
        --collect-data opencc --collect-data sacremoses `
        --collect-data argostranslate --collect-binaries ctranslate2 `
        --collect-data onnxruntime --collect-binaries onnxruntime `
        --exclude-module spacy --exclude-module stanza sidecar/worker.py
    if ($LASTEXITCODE -ne 0) { throw 'PyInstaller could not build the Argos sidecar.' }
} finally {
    Pop-Location
}
