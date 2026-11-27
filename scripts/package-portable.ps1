param(
    [string]$ReleaseDir = (Join-Path $PSScriptRoot '../src-tauri/target/release'),
    [string]$RuntimeDir
)

$ErrorActionPreference = 'Stop'
$release = (Get-Item -LiteralPath $ReleaseDir).FullName
$app = Get-Item -LiteralPath (Join-Path $release 'auto-translate.exe')
$worker = Get-Item -LiteralPath (Join-Path $release 'argos-worker.exe')

if (-not $RuntimeDir) {
    # Use Visual Studio's redistributable files so the ZIP can run without a separate VC++ installer.
    $redist = $env:VCToolsRedistDir
    if (-not $redist) {
        $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio/Installer/vswhere.exe'
        $install = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
        if ($LASTEXITCODE -ne 0 -or -not $install) { throw 'Could not locate Visual Studio x64 tools.' }
        $redist = Get-ChildItem -LiteralPath (Join-Path $install 'VC/Redist/MSVC') -Directory |
            Where-Object { $_.Name -as [version] } |
            Sort-Object { [version]$_.Name } -Descending |
            Select-Object -First 1 -ExpandProperty FullName
    }
    if ($redist) {
        $RuntimeDir = Get-ChildItem -Path (Join-Path $redist 'x64/Microsoft.VC*.CRT') -Directory |
            Select-Object -First 1 -ExpandProperty FullName
    }
}
if (-not $RuntimeDir -or -not (Test-Path -LiteralPath (Join-Path $RuntimeDir 'msvcp140.dll') -PathType Leaf)) {
    throw 'Microsoft C++ x64 redistributable DLLs were not found in the Visual Studio toolchain.'
}
$runtime = Get-ChildItem -LiteralPath $RuntimeDir -Filter '*.dll' -File

$bundle = Join-Path $release 'bundle/portable'
New-Item -ItemType Directory -Force $bundle | Out-Null
$destination = Join-Path $bundle "AutoTranslate_$($app.VersionInfo.ProductVersion)_x64-portable.zip"
# Publish the archive only after all entries are written so a failed rebuild keeps the previous ZIP.
$pending = Join-Path $bundle ".$([guid]::NewGuid()).tmp"
try {
    $zip = [IO.Compression.ZipFile]::Open($pending, [IO.Compression.ZipArchiveMode]::Create)
    try {
        foreach ($file in (@($app, $worker) + @($runtime))) {
            [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip, $file.FullName, $file.Name) | Out-Null
        }
    } finally {
        $zip.Dispose()
    }
    [IO.File]::Move($pending, $destination, $true)
    Write-Output "Portable ZIP: $destination"
} finally {
    [IO.File]::Delete($pending)
}
