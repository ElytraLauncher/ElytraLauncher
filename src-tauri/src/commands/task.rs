//! 下载任务命令：注册与 spawn 在 task/ 域，命令只传参。

use elytra_domain::error::CoreError;
use std::path::{Path, PathBuf};
use tauri::AppHandle;

use crate::sink::sink;
use elytra_domain::game::modpack::{
    cache_key, inspect_pack, resolve_version_meta, ModpackRequest, ModpackTarget, PackInspection,
    PackSource,
};
use elytra_domain::persist::downloader_config;
use elytra_domain::task::export::spawn_modpack_export;
use elytra_domain::task::{
    self, files, model, modpack, repair, spawn_download, spawn_install_jdk, spawn_task_with_sink,
    store,
};
use elytra_domain::util::sanitize_fs_name;

/// 提交完整下载/安装任务（注册 TaskManager 并后台执行），返回任务 id；注册/spawn/快照走 task::spawn_download。
#[tauri::command]
pub async fn start_download(
    app: AppHandle,
    task: model::DownloadTask,
) -> Result<String, CoreError> {
    task::spawn_download(sink(&app), task)
}

#[tauri::command]
pub async fn download_files(
    app: AppHandle,
    task: model::DownloadFilesTask,
) -> Result<String, CoreError> {
    files::spawn_files_task(sink(&app), task)
}

#[tauri::command]
pub async fn download_single_file(
    app: AppHandle,
    task: model::DownloadFileTask,
) -> Result<String, CoreError> {
    task.validate()?;
    let batch = model::DownloadFilesTask {
        version_dir_name: task.version_dir_name,
        files: vec![model::DownloadFileItem {
            kind: task.kind,
            url: task.url,
            filename: task.filename,
            replace: Vec::new(),
        }],
    };
    files::spawn_files_task(sink(&app), batch)
}

#[tauri::command]
pub async fn scan_missing_files(
    version_dir_name: String,
) -> Result<repair::MissingReport, CoreError> {
    repair::scan_missing(&version_dir_name).await
}

/// 提交补全任务（只下载实际缺失部分，步骤按缺失动态生成），返回任务 id。
#[tauri::command]
pub async fn submit_missing_download(
    app: AppHandle,
    version_dir_name: String,
) -> Result<String, CoreError> {
    let report = repair::scan_missing(&version_dir_name).await?;

    let steps = repair::repair_step_specs(&report);
    spawn_task_with_sink(
        sink(&app),
        format!("{} 版本修复", version_dir_name),
        model::TaskText::new(
            "task.backend.name.repair",
            &[("version", version_dir_name.clone())],
        ),
        steps,
        task::store::JobSpec::Repair {
            version_dir_name: version_dir_name.clone(),
        },
        move |a, cancel, progress| {
            tauri::async_runtime::spawn(async move {
                repair::run_repair_task(a, &cancel, &progress, &version_dir_name, report).await;
            });
        },
    )
}

/// 提交 JDK 安装任务（下载缺失 Java 运行时）；完成后自动注册进 jdk 配置，返回任务 id。
#[tauri::command]
pub async fn submit_install_jdk(app: AppHandle, major: u32) -> Result<String, CoreError> {
    task::spawn_install_jdk(sink(&app), major)
}

/// 上次进程残留的未完成任务（供恢复横幅）；本进程创建的 running/paused 快照属于当前会话，
/// 任务列表已在展示，不能当作「上次未完成」返回（否则提交下载后立即误报）。
#[tauri::command]
pub async fn list_interrupted_tasks() -> Vec<store::InterruptedJob> {
    let mut jobs = store::list_interrupted_async().await;
    jobs.retain(|j| !task::is_own_task(&j.id));
    jobs
}

/// 恢复中断任务：读快照 → 以恢复凭证重新提交（幂等重跑，已下载文件 sha1 命中自动跳过），返回新任务 id。
#[tauri::command]
pub async fn resume_task(app: AppHandle, task_id: String) -> Result<String, CoreError> {
    let (_name, spec) = store::load_spec(&task_id)
        .ok_or_else(|| err_keyed!("errors.task.snapshotMissing", "任务快照不存在或已过期"))?;
    // 恢复即重跑：旧快照删除，spawn 时写入新快照（新 task_id）
    task::store::remove_snapshot(&task_id);
    match spec {
        store::JobSpec::Download(task) => spawn_download(sink(&app), task),
        store::JobSpec::Files(task) => {
            // 社区资源无校验数据，恢复 = 重新开始：先清掉上次中断残留的 .elytra-part
            // 半截临时文件（可能被占用/干扰校验）。
            files::cleanup_file_parts(&task);
            files::spawn_files_task(sink(&app), task)
        }
        store::JobSpec::Repair { version_dir_name } => {
            submit_missing_download(app, version_dir_name).await
        }
        store::JobSpec::InstallJdk { major } => spawn_install_jdk(sink(&app), major),
        store::JobSpec::ModpackInstall(spec) => install_modpack(app, spec.request).await,
        store::JobSpec::ExportModpack {
            version_name,
            save_path,
            format,
        } => spawn_modpack_export(sink(&app), version_name, save_path, format),
    }
}

#[tauri::command]
pub fn dismiss_interrupted_task(task_id: String) {
    store::remove_snapshot(&task_id);
}

/// 暂停任务：停下载、保留已下载目录与快照（status=paused），前端可"继续"（resume_task 重跑）。
#[tauri::command]
pub fn pause_task(task_id: String) -> Result<(), CoreError> {
    if !task::global().pause(&task_id) {
        bail_key!("errors.task.notFound", "任务不存在或已结束{task_id}");
    }
    Ok(())
}

#[tauri::command]
pub async fn cancel_task(app: AppHandle, task_id: String) -> Result<(), CoreError> {
    task::global().cancel(&task_id);
    // 立即广播取消态：cancel() 只改内存不发事件，否则心跳事件会把卡片重置回运行中。
    if let Some(p) = task::global()
        .list()
        .into_iter()
        .find(|p| p.task_id == task_id && p.status == model::TaskStatus::Cancelled)
    {
        task::emit(sink(&app).as_ref(), &p);
    }
    Ok(())
}

/// 对挂起等待决策的任务（WaitingForUser）作出选择：skip=跳过该文件继续，retry=重试，cancel=取消任务；非等待状态返回错误。
#[tauri::command]
pub fn decide_waiting_task(task_id: String, action: String) -> Result<(), CoreError> {
    let decision = match action.as_str() {
        "skip" => task::WaitingDecision::Skip,
        "retry" => task::WaitingDecision::Retry,
        "cancel" => task::WaitingDecision::Cancel,
        _ => bail_key!("errors.task.unknownDecision", "未知决策\n{action}"),
    };
    if task::global().decide(&task_id, decision) {
        Ok(())
    } else {
        Err(err_keyed!("errors.task.notWaiting", "任务未处于等待状态"))
    }
}

/// 任务是否仍注册（存在 = 运行中；终态已移除）；前端预注册后查询，查不到 = 竞态应清理卡片。
#[tauri::command]
pub fn task_exists(task_id: String) -> bool {
    task::global().exists(&task_id)
}

/// 任务改写的实例目录：前端据此在任务完成前禁用启动；整合包目录解析前按包名前缀匹配。
#[derive(serde::Serialize)]
pub struct TaskVersionScope {
    pub version: String,
    pub prefix: bool,
}

#[tauri::command]
pub async fn get_task_version_scope(task_id: String) -> Option<TaskVersionScope> {
    tauri::async_runtime::spawn_blocking(move || {
        let (_, spec) = store::load_spec(&task_id)?;
        let (version, prefix) = match spec {
            store::JobSpec::Download(task) => {
                (task.version_dir_name.unwrap_or(task.version_id), false)
            }
            store::JobSpec::Files(task) => (task.version_dir_name, false),
            store::JobSpec::Repair { version_dir_name } => (version_dir_name, false),
            store::JobSpec::ModpackInstall(spec) => {
                // 本地包目录名由包内清单决定；优先用只读解析结果，失败再退回请求名。
                let parsed = match &spec.request.source {
                    PackSource::Local { path } => inspect_pack(Path::new(path), &spec.request).ok(),
                    PackSource::Online { .. } => None,
                };
                let version = match &spec.request.target {
                    ModpackTarget::Existing { dir_name } => dir_name.clone(),
                    ModpackTarget::New | ModpackTarget::Auto => parsed
                        .map(|info| info.display_name)
                        .unwrap_or_else(|| sanitize_fs_name(&spec.request.name, "modpack")),
                };
                (version, true)
            }
            store::JobSpec::InstallJdk { .. } | store::JobSpec::ExportModpack { .. } => {
                return None
            }
        };
        Some(TaskVersionScope { version, prefix })
    })
    .await
    .ok()
    .flatten()
}

// ── 整合包安装（单任务卡片，步骤表动态增长）──

/// 本地整合包与既有实例的匹配原因。
#[derive(serde::Serialize)]
pub struct ModpackMatch {
    pub dir_name: String,
    /// source / name / identity
    pub kind: String,
}

#[derive(serde::Serialize)]
pub struct LocalModpackInspection {
    pub inspection: PackInspection,
    pub cache_key: String,
    pub matched: Option<ModpackMatch>,
}

/// 本地导入前只读解析包内 JSON/JAR，并匹配同源/同名/同版本 loader 的本地实例。
#[tauri::command]
pub async fn inspect_local_modpack(path: String) -> Result<LocalModpackInspection, CoreError> {
    tauri::async_runtime::spawn_blocking(move || -> Result<LocalModpackInspection, CoreError> {
        let path = PathBuf::from(path);
        if !path.is_file() {
            bail_key!(
                "errors.task.modpackFileMissing",
                "整合包文件不存在\n{}",
                path.display()
            );
        }
        let name = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .filter(|stem| !stem.trim().is_empty())
            .unwrap_or_else(|| "modpack".to_string());
        let request = ModpackRequest {
            name,
            source: PackSource::Local {
                path: path.display().to_string(),
            },
            icon_url: None,
            target: ModpackTarget::Auto,
        };
        let inspection = inspect_pack(&path, &request)?;
        let key = cache_key(&request);
        let minecraft_dir = downloader_config().minecraft_dir_abs();
        let matched = match_local_pack(&minecraft_dir, &inspection, &key);
        Ok(LocalModpackInspection {
            inspection,
            cache_key: key,
            matched,
        })
    })
    .await
    .map_err(common_err_ctx_key!(
        "errors.version.read",
        "读取整合包信息失败"
    ))?
}

fn match_local_pack(
    minecraft_dir: &Path,
    inspection: &PackInspection,
    cache_key: &str,
) -> Option<ModpackMatch> {
    let versions = minecraft_dir.join("versions");
    if let Some(dir_name) = find_pack_marker(&versions, cache_key) {
        return Some(ModpackMatch {
            dir_name,
            kind: "source".into(),
        });
    }
    if versions.join(&inspection.display_name).is_dir() {
        return Some(ModpackMatch {
            dir_name: inspection.display_name.clone(),
            kind: "name".into(),
        });
    }
    find_identity_dir(&versions, &inspection.identity).map(|dir_name| ModpackMatch {
        dir_name,
        kind: "identity".into(),
    })
}

/// 同 cache_key 的最新标记目录（用户选过“新建实例”时可能有多份）。
fn find_pack_marker(versions: &Path, cache_key: &str) -> Option<String> {
    let entries = std::fs::read_dir(versions).ok()?;
    let mut best: Option<(u64, String)> = None;
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(dir.join("elytra-pack.json")) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        if value["cache_key"].as_str() != Some(cache_key) {
            continue;
        }
        let mtime = std::fs::metadata(&dir)
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        if best
            .as_ref()
            .is_none_or(|(best_mtime, _)| mtime > *best_mtime)
        {
            best = Some((mtime, entry.file_name().to_string_lossy().into_owned()));
        }
    }
    best.map(|(_, id)| id)
}

fn find_identity_dir(versions: &Path, identity: &str) -> Option<String> {
    if identity.is_empty() {
        return None;
    }
    let entries = std::fs::read_dir(versions).ok()?;
    for entry in entries.flatten() {
        if !entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
            continue;
        }
        let id = entry.file_name().to_string_lossy().into_owned();
        let (mc, loader, version) = resolve_version_meta(&entry.path(), &id);
        let local = if loader == "vanilla" {
            mc
        } else if let Some(version) = version {
            format!("{mc}-{loader}-{version}")
        } else {
            format!("{mc}-{loader}")
        };
        if local == identity {
            return Some(id);
        }
    }
    None
}

/// 安装整合包（自动嗅探 Modrinth / CurseForge / MultiMC·Prism / HMCL / MCBBS / PCL / 完整目录，不按扩展名判断）：单任务承载 包体下载/解析 → 本体+ModLoader → 内容+覆盖解压；恢复 = 重跑整卡（各环节幂等），返回任务 id。
#[tauri::command]
pub async fn install_modpack(app: AppHandle, request: ModpackRequest) -> Result<String, CoreError> {
    if request.name.trim().is_empty() {
        return Err(err_keyed!(
            "errors.task.modpackNameEmpty",
            "整合包名称不能为空"
        ));
    }
    match &request.source {
        PackSource::Local { path } if path.trim().is_empty() => {
            return Err(err_keyed!(
                "errors.task.modpackPathEmpty",
                "整合包文件路径不能为空"
            ));
        }
        PackSource::Online { url, .. } if url.trim().is_empty() => {
            return Err(err_keyed!(
                "errors.task.modpackUrlEmpty",
                "整合包下载地址不能为空"
            ));
        }
        _ => {}
    }
    if let PackSource::Local { path } = &request.source {
        if !Path::new(path).is_file() {
            bail_key!("errors.task.modpackFileMissing", "整合包文件不存在\n{path}");
        }
    }

    let steps = task::modpack::initial_step_specs(&request);
    spawn_task_with_sink(
        sink(&app),
        format!("整合包：{}", request.name),
        model::TaskText::new(
            "task.backend.name.modpack",
            &[("name", request.name.clone())],
        ),
        steps,
        task::store::JobSpec::ModpackInstall(task::model::ModpackInstallSpec {
            request: request.clone(),
        }),
        move |a, cancel, progress| {
            tauri::async_runtime::spawn(async move {
                modpack::run_install(a, &cancel, &progress, &request).await;
            });
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repair_spec() -> store::JobSpec {
        store::JobSpec::Repair {
            version_dir_name: "26.2".into(),
        }
    }

    #[test]
    fn local_modpack_match_prefers_source_then_name() {
        let mc = tempfile::tempdir().unwrap();
        let versions = mc.path().join("versions");
        let old = versions.join("Old-1.0");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(
            old.join("elytra-pack.json"),
            r#"{"cache_key":"key-source","mc_version":"1.21.1"}"#,
        )
        .unwrap();
        let inspection = PackInspection {
            name: "Pack".into(),
            version: "v1.0".into(),
            mc_version: "1.21.1".into(),
            loader: None,
            optifine: None,
            display_name: "Pack-1.0".into(),
            identity: "1.21.1".into(),
        };
        let matched = match_local_pack(mc.path(), &inspection, "key-source").unwrap();
        assert_eq!(matched.kind, "source");
        assert_eq!(matched.dir_name, "Old-1.0");

        let named = versions.join("Pack-1.0");
        std::fs::create_dir_all(&named).unwrap();
        let matched = match_local_pack(mc.path(), &inspection, "other").unwrap();
        assert_eq!(matched.kind, "name");
        assert_eq!(matched.dir_name, "Pack-1.0");
    }

    /// 本进程创建的 running 快照属于当前会话，不得作为「上次未完成」返回；跨进程残留仍须返回。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn interrupted_list_excludes_current_session_snapshots() {
        let (own_id, _cancel, _progress) =
            task::global().create("本会话任务", &model::TaskText::default(), &[]);
        store::save_snapshot(
            &own_id,
            "本会话任务",
            &repair_spec(),
            model::TaskStatus::Running,
        );

        let foreign_id = format!("test_foreign_list_{}", std::process::id());
        store::remove_snapshot(&foreign_id);
        store::save_snapshot(
            &foreign_id,
            "上次任务",
            &repair_spec(),
            model::TaskStatus::Running,
        );

        let jobs = list_interrupted_tasks().await;
        assert!(
            !jobs.iter().any(|j| j.id == own_id),
            "本进程 running 快照不应出现在恢复横幅"
        );
        assert!(
            jobs.iter().any(|j| j.id == foreign_id),
            "跨进程残留快照应可恢复"
        );

        task::global().remove(&own_id);
        store::remove_snapshot(&own_id);
        store::remove_snapshot(&foreign_id);
    }
}
