// Shared launcher for the bundled Python worker. Keeping it here avoids a
// circular dependency between the ASR, translation and smart-turn modules.
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn command(path: &Path) -> Command {
    let mut command = Command::new(path);
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW keeps the desktop UI limited to subtitles and settings.
    command
}

pub fn path() -> Result<PathBuf, &'static str> {
    #[cfg(debug_assertions)]
    {
        let path = std::env::var_os("AUTO_TRANSLATE_ARGOS")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("binaries/argos-worker-x86_64-pc-windows-msvc.exe")
            });
        if path.is_file() {
            return Ok(path);
        }
    }
    let path = std::env::current_exe()
        .map_err(|_| "translator_unavailable")?
        .with_file_name("argos-worker.exe");
    path.is_file()
        .then_some(path)
        .ok_or("translator_unavailable")
}
