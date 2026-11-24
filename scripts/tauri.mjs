import { spawnSync } from 'node:child_process'
import { existsSync } from 'node:fs'
import { createRequire } from 'node:module'
import { delimiter, join } from 'node:path'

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
  // libclang.dll comes from mise (conda:libclang); clang-sys only reads LIBCLANG_PATH, not PATH.
  const hasLibclang = dir => existsSync(join(dir, 'libclang.dll'))
  const clangDirectory = [process.env.LIBCLANG_PATH, ...process.env.Path?.split(delimiter) ?? []]
    .filter(Boolean).find(hasLibclang)
  if (!clangDirectory) throw Error('libclang.dll not found. Run `mise install` or set LIBCLANG_PATH.')
  process.env.LIBCLANG_PATH = clangDirectory
}

try {
  if (process.platform === 'win32' && ['dev', 'build'].includes(args[0]) && !args.some(arg => ['--help', '-h'].includes(arg))) {
    windowsToolchain()
  }
  const cli = createRequire(import.meta.url).resolve('@tauri-apps/cli/tauri.js')
  const child = spawnSync(process.execPath, [cli, ...args], { stdio: 'inherit' })
  process.exitCode = child.status ?? 1
} catch (error) {
  console.error(error.message)
  process.exitCode = 1
}
