use crate::Application;
use crate::asr::{Acceleration, AsrModel};
use crate::lifecycle::update_status;
use crate::worker;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{BufRead, BufReader};
use std::os::windows::fs::MetadataExt;
use std::path::Path;
use std::sync::atomic::Ordering::Relaxed;
use tauri::{AppHandle, Emitter, Manager, State};

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ModelProgress {
    file: String,
    downloaded: u64,
    total: u64,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct ModelStatus {
    id: String,
    ready: bool,
    installed: usize,
    total: usize,
}

const MODEL_MANIFEST: &str = include_str!("../../sidecar/model-sources.json");

#[derive(Deserialize)]
struct ModelAsset {
    file: String,
    tier: Option<String>,
    runtime: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct UnusedModel {
    file: String,
    bytes: u64,
}

#[tauri::command]
pub(crate) fn model_directory(state: State<'_, Application>) -> String {
    state.default_model_directory.to_string_lossy().into_owned()
}

#[tauri::command]
pub(crate) async fn get_model_status(
    app: AppHandle,
    asr_model: AsrModel,
) -> Result<Vec<ModelStatus>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<Application>();
        let output = worker::command(&worker::path()?)
            .arg("--model-status")
            .arg(&state.default_model_directory)
            .args(["--asr-model", asr_model.id()])
            .output()
            .map_err(|_| "model_status_failed")?;
        if !output.status.success() {
            return Err("model_status_failed");
        }
        serde_json::from_slice(&output.stdout).map_err(|_| "model_status_failed")
    })
    .await
    .map_err(|_| "model_status_failed")?
}

fn unused_model_files(
    root: &Path,
    model: AsrModel,
    acceleration: Acceleration,
) -> Result<Vec<UnusedModel>, &'static str> {
    // Junctions can redirect an otherwise regular filename outside the model directory.
    const REPARSE_POINT: u32 = 0x400;
    for directory in root.ancestors() {
        match fs::symlink_metadata(directory) {
            Ok(metadata)
                if metadata.is_dir() && metadata.file_attributes() & REPARSE_POINT == 0 => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && directory == root => {
                return Ok(Vec::new());
            }
            _ => return Err("model_cleanup_failed"),
        }
    }
    let assets: Vec<ModelAsset> =
        serde_json::from_str(MODEL_MANIFEST).map_err(|_| "model_cleanup_failed")?;
    let mut files = Vec::new();
    for asset in assets {
        let unused = asset.tier.as_deref().is_some_and(|tier| tier != model.id())
            || (acceleration == Acceleration::Cpu && asset.runtime.as_deref() == Some("gpu"));
        if !unused {
            continue;
        }
        if Path::new(&asset.file)
            .file_name()
            .and_then(|name| name.to_str())
            != Some(&asset.file)
        {
            return Err("model_cleanup_failed");
        }
        match fs::symlink_metadata(root.join(&asset.file)) {
            Ok(metadata)
                if metadata.is_file() && metadata.file_attributes() & REPARSE_POINT == 0 =>
            {
                files.push(UnusedModel {
                    file: asset.file,
                    bytes: metadata.len(),
                });
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err("model_cleanup_failed"),
        }
    }
    Ok(files)
}

fn clean_model_files(
    root: &Path,
    model: AsrModel,
    acceleration: Acceleration,
    confirmed: &[String],
) -> Result<usize, &'static str> {
    let files = unused_model_files(root, model, acceleration)?;
    if !files.iter().map(|item| &item.file).eq(confirmed) {
        return Err("model_cleanup_changed");
    }
    for item in &files {
        fs::remove_file(root.join(&item.file)).map_err(|_| "model_cleanup_failed")?;
    }
    Ok(files.len())
}

#[tauri::command]
pub(crate) async fn get_unused_models(app: AppHandle) -> Result<Vec<UnusedModel>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<Application>();
        let control = state.control.lock().unwrap();
        if control.run.is_some() || state.preparing_models.load(Relaxed) {
            return Err("pipeline_busy");
        }
        unused_model_files(
            &state.default_model_directory,
            control.settings.asr_model,
            control.settings.acceleration,
        )
    })
    .await
    .map_err(|_| "model_cleanup_failed")?
}

#[tauri::command]
pub(crate) async fn clean_unused_models(
    app: AppHandle,
    files: Vec<String>,
) -> Result<usize, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<Application>();
        // Keep the current preset and the idle/download state stable until deletion finishes.
        let control = state.control.lock().unwrap();
        if control.run.is_some() || state.preparing_models.load(Relaxed) {
            return Err("pipeline_busy");
        }
        clean_model_files(
            &state.default_model_directory,
            control.settings.asr_model,
            control.settings.acceleration,
            &files,
        )
    })
    .await
    .map_err(|_| "model_cleanup_failed")?
}

#[tauri::command]
pub(crate) async fn prepare_models(
    app: AppHandle,
    group: String,
    repair: Option<bool>,
) -> Result<String, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<Application>();
        let (path, model) = {
            let control = state.control.lock().unwrap();
            // Downloads can replace weights, so they must not overlap an active recognizer.
            if control.run.is_some() || state.preparing_models.swap(true, Relaxed) {
                return Err("pipeline_busy");
            }
            (
                state.default_model_directory.clone(),
                control.settings.asr_model,
            )
        };
        let result = (|| {
            let mut command = worker::command(&worker::path()?);
            command
                .arg("--prepare-models")
                .arg(&path)
                .arg("--asr-model")
                .arg(model.id())
                .arg("--model-group")
                .arg(&group);
            if repair == Some(true) && group == "liveTranslation" {
                command.arg("--repair");
            }
            let mut child = command
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .map_err(|_| "model_setup_failed")?;
            if let Some(stderr) = child.stderr.take() {
                // The sidecar reports download progress as prefixed JSON lines.
                for line in BufReader::new(stderr).lines().map_while(|line| line.ok()) {
                    if let Some(payload) = line.strip_prefix("AUTOTRANSLATE_PROGRESS ")
                        && let Ok(progress) = serde_json::from_str::<ModelProgress>(payload)
                    {
                        let _ = app.emit_to("settings", "model-progress", progress);
                    }
                }
            }
            if !child.wait().map_err(|_| "model_setup_failed")?.success() {
                return Err("model_setup_failed");
            }
            Ok(path.to_string_lossy().into_owned())
        })();
        let mut control = state.control.lock().unwrap();
        state.preparing_models.store(false, Relaxed);
        if result.is_ok()
            && control.settings.asr_model == model
            && state.default_model_directory == path
            // A download from a different stage cannot clear the last missing-model error.
            && matches!(
                (control.status.message, group.as_str()),
                (Some("asr_model_missing"), "recognition")
                    | (Some("vad_model_missing"), "vad")
                    | (Some("smart_turn_unavailable"), "smartTurn")
                    | (Some("qwen_runtime_missing"), "runtime" | "gpuRuntime")
                    | (Some("model_missing"), "runtime" | "liveTranslation" | "finalTranslation")
            )
        {
            update_status(&app, &mut control, "idle", None, None);
        }
        result
    })
    .await
    .map_err(|_| "model_setup_failed")?
}

#[cfg(test)]
mod tests {
    use super::{Acceleration, AsrModel, clean_model_files, unused_model_files};
    use std::fs;
    use std::path::Path;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn cleanup_only_removes_confirmed_inactive_model_files() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join(format!("tmp/unused-models-{nonce}"));
        fs::create_dir_all(&root).unwrap();
        let active = "Qwen3-ASR-0.6B-Q8_0.gguf";
        let inactive = "Qwen3-ASR-0.6B-BF16.gguf";
        let projector = "mmproj-Qwen3-ASR-0.6B-BF16.gguf";
        let gpu = "llama-b12606-bin-win-vulkan-x64.zip";
        let preserved = [
            active,
            "mmproj-Qwen3-ASR-0.6B-Q8_0.gguf",
            "llama-b12606-bin-win-cpu-x64.zip",
            "Hy-MT2-1.8B-Q4_K_M.gguf",
            "ggml-silero-v6.2.0.bin",
            "my-audio.gguf",
        ];
        for name in preserved.into_iter().chain([inactive, projector, gpu]) {
            fs::write(root.join(name), b"fixture").unwrap();
        }
        let non_regular = root.join("Qwen3-ASR-1.7B-Q8_0.gguf");
        fs::create_dir(&non_regular).unwrap();
        fs::write(non_regular.join("keep.txt"), b"fixture").unwrap();

        let files = unused_model_files(&root, AsrModel::Low, Acceleration::Cpu).unwrap();
        assert_eq!(
            files
                .iter()
                .map(|item| item.file.as_str())
                .collect::<Vec<_>>(),
            [inactive, projector, gpu]
        );
        assert!(files.iter().all(|item| item.bytes == 7));
        let confirmed: Vec<_> = files.into_iter().map(|item| item.file).collect();

        assert_eq!(
            clean_model_files(&root, AsrModel::Medium, Acceleration::Cpu, &confirmed),
            Err("model_cleanup_changed")
        );
        assert_eq!(
            clean_model_files(&root, AsrModel::Low, Acceleration::Auto, &confirmed),
            Err("model_cleanup_changed")
        );
        assert!(root.join(inactive).exists() && root.join(gpu).exists());

        assert_eq!(
            clean_model_files(&root, AsrModel::Low, Acceleration::Cpu, &confirmed),
            Ok(3)
        );
        for name in preserved {
            assert!(root.join(name).is_file());
            fs::remove_file(root.join(name)).unwrap();
        }
        assert!(
            [inactive, projector, gpu]
                .iter()
                .all(|name| !root.join(name).exists())
        );
        assert!(non_regular.join("keep.txt").is_file());
        fs::remove_file(non_regular.join("keep.txt")).unwrap();
        fs::remove_dir(non_regular).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn saved_recognizer_presets_match_the_download_manifest() {
        let manifest: Vec<serde_json::Value> = serde_json::from_str(super::MODEL_MANIFEST).unwrap();
        for preset in ["low", "medium", "high"] {
            let settings: crate::Settings =
                serde_json::from_value(serde_json::json!({"asrModel": preset})).unwrap();
            assert_eq!(settings.asr_model.id(), preset);
            for role in ["weights", "projector"] {
                assert!(
                    manifest
                        .iter()
                        .any(|entry| entry["tier"] == preset && entry["role"] == role)
                );
            }
        }
    }
}
