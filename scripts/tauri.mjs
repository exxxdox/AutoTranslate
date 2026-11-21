import { spawnSync } from 'node:child_process'
import { existsSync, mkdirSync, realpathSync } from 'node:fs'
import { createRequire } from 'node:module'
import { delimiter, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const root = fileURLToPath(new URL('..', import.meta.url))
const args = process.argv.slice(2)

function windowsToolchain() {
  const installer = process.env['ProgramFiles(x86)']
  const vswhere = installer && join(installer, 'Microsoft Visual Studio', 'Installer', 'vswhere.exe')
  if (process.env.VSCMD_ARG_TGT_ARCH !== 'x64' && vswhere && existsSync(vswhere)) {
    const found = spawnSync(vswhere, ['-latest', '-products', '*', '-requires',
      'Microsoft.VisualStudio.Component.VC.Tools.x86.x64', '-property', 'installationPath'], { encoding: 'utf8' })
    const install = found.stdout?.trim()
    if (install) {
      const developerCommand = join(install, 'Common7', 'Tools', 'VsDevCmd.bat')
      const result = spawnSync('cmd.exe', ['/d', '/s', '/c',
        '""%AUTOTRANSLATE_VSDEVCMD%" -arch=x64 -host_arch=x64 >nul && set"'], {
        encoding: 'utf8', windowsVerbatimArguments: true,
        env: { ...process.env, AUTOTRANSLATE_VSDEVCMD: developerCommand },
      })
      if (result.status !== 0) throw Error('Could not initialize the Visual Studio x64 tools.')
      for (const line of result.stdout.split(/\r?\n/)) {
        const separator = line.indexOf('=')
        if (separator > 0) process.env[line.slice(0, separator)] = line.slice(separator + 1)
      }
    }
  }
  // The VS toolchain ships CMake and Ninja together when its CMake component is installed.
  if (!process.env.CMAKE_GENERATOR && process.env.Path?.split(delimiter).some(dir => existsSync(join(dir, 'ninja.exe')))) {
    process.env.CMAKE_GENERATOR = 'Ninja'
  }

  const sdk = process.env.VULKAN_SDK ?? join(root, 'tmp', 'vulkan-sdk')
  if (!['Include/vulkan/vulkan_core.h', 'Lib/vulkan-1.lib', 'Bin/glslc.exe'].every(file => existsSync(join(sdk, file)))) {
    throw Error('Install the Windows x64 Vulkan SDK and set VULKAN_SDK to its installation directory.')
  }
  process.env.VULKAN_SDK = sdk
  const toolDirectory = join(root, 'tmp', 'windows-tools')
  const bundled = join(toolDirectory, 'clang', 'native')
  const clangCandidates = [process.env.LIBCLANG_PATH,
    ...[process.env.ProgramW6432, process.env.ProgramFiles].filter(Boolean).map(dir => join(dir, 'LLVM', 'bin')),
    bundled, join(root, 'tmp', 'argos-venv', 'Lib', 'site-packages', 'clang', 'native'),
  ]
  const clangDirectory = clangCandidates.find(path => {
    if (!path) return false
    if (/(?:^|[\\/])(?:lib)?clang\.dll$/i.test(path)) return existsSync(path)
    return ['libclang.dll', 'clang.dll'].some(dll => existsSync(join(path, dll)))
  })
  if (clangDirectory) {
    process.env.LIBCLANG_PATH = clangDirectory
  } else {
    // Keep this build-time DLL outside the Argos runtime and the installation package.
    const result = spawnSync('uv.exe', ['pip', 'install', '--python', '3.12', '--only-binary', ':all:',
      '--target', toolDirectory, 'libclang==18.1.1'], {
      stdio: 'inherit', env: { ...process.env, UV_CACHE_DIR: process.env.UV_CACHE_DIR ?? join(root, 'tmp', 'uv-argos-cache') },
    })
    if (result.status !== 0 || !existsSync(join(bundled, 'libclang.dll'))) {
      throw Error('Whisper needs libclang.dll. Install LLVM and set LIBCLANG_PATH, or make uv and Python 3.12 available.')
    }
    process.env.LIBCLANG_PATH = bundled
  }
}

function shortWindowsTarget() {
  if (process.env.CARGO_TARGET_DIR) return
  // The nested Vulkan shader build can exceed MSVC's path limit in the normal Cargo target.
  const targetRoot = join(root, 'tmp')
  mkdirSync(targetRoot, { recursive: true })
  const target = realpathSync.native(targetRoot)
  const candidates = ['V:', 'W:', 'X:', 'Y:', 'Z:']
  // Concurrent builds and repeated dev starts share the same mapping for this Windows session.
  const isTargetDrive = candidate => {
    try {
      return realpathSync.native(`${candidate}\\`) === target
    } catch {
      return false
    }
  }
  const drive = candidates.find(isTargetDrive) ?? candidates.find(candidate =>
    spawnSync('subst.exe', [candidate, target], { stdio: 'ignore' }).status === 0 || isTargetDrive(candidate))
  if (!drive) throw Error('Could not map a short Cargo target path. Set CARGO_TARGET_DIR to a short absolute directory.')
  const folder = drive[0].toLowerCase()
  process.env.CARGO_TARGET_DIR = `${drive}\\${folder}`
  console.log(`Cargo output: ${join(targetRoot, folder)}`)
}

try {
  if (process.platform === 'win32' && ['dev', 'build'].includes(args[0]) && !args.some(arg => ['--help', '-h'].includes(arg))) {
    windowsToolchain()
    shortWindowsTarget()
  }
  const cli = createRequire(import.meta.url).resolve('@tauri-apps/cli/tauri.js')
  const child = spawnSync(process.execPath, [cli, ...args], { stdio: 'inherit' })
  process.exitCode = child.status ?? 1
} catch (error) {
  console.error(error.message)
  process.exitCode = 1
}
