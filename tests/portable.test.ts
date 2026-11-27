import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import test from 'node:test'

test('portable ZIP contains the app and worker side by side', { skip: process.platform !== 'win32' }, () => {
  mkdirSync('tmp', { recursive: true })
  const release = mkdtempSync('tmp/portable-test-')
  try {
    const app = join(release, 'auto-translate.exe')
    const worker = join(release, 'argos-worker.exe')
    // Use a small Windows executable with real version metadata for the package name.
    copyFileSync(join(process.env.SystemRoot!, 'System32', 'where.exe'), app)
    writeFileSync(worker, 'worker')
    writeFileSync(join(release, 'auto_translate.pdb'), 'debug symbols')
    const runtime = join(release, 'crt')
    mkdirSync(runtime)
    writeFileSync(join(runtime, 'msvcp140.dll'), 'C++ runtime')

    execFileSync('pwsh', ['-NoProfile', '-File', 'scripts/package-portable.ps1', release, runtime])

    const bundle = join(release, 'bundle', 'portable')
    const archives = readdirSync(bundle)
    assert.equal(archives.length, 1)
    assert.match(archives[0], /^AutoTranslate_.+_x64-portable\.zip$/)
    const archive = join(bundle, archives[0])
    assert.deepEqual(execFileSync('tar.exe', ['-tf', archive], { encoding: 'utf8' }).trim().split(/\r?\n/).sort(),
      ['argos-worker.exe', 'auto-translate.exe', 'msvcp140.dll'])
    assert.deepEqual(execFileSync('tar.exe', ['-xOf', archive, 'auto-translate.exe']), readFileSync(app))
    assert.deepEqual(execFileSync('tar.exe', ['-xOf', archive, 'argos-worker.exe']), readFileSync(worker))
  } finally {
    rmSync(release, { recursive: true, force: true })
  }
})
