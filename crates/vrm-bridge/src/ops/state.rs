use crate::il2cpp::{GcHandle, Il2CppApi, Il2CppObject};
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::ffi::c_void;
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

static BG_INITIALIZED: AtomicBool = AtomicBool::new(false);
static GENERATION: AtomicU64 = AtomicU64::new(1);
static LAST_ENGINE_PTR: AtomicU64 = AtomicU64::new(0);
static LAST_SAVED_PATH: Mutex<String> = Mutex::new(String::new());
static VROID_PERSISTENT_DATA_DIR: std::sync::OnceLock<std::path::PathBuf> =
    std::sync::OnceLock::new();

pub struct LiveModel {
    pub avatar_editor: *mut Il2CppObject,
    pub main_vm: *mut Il2CppObject,
    pub main_model: *mut Il2CppObject,
    pub global_bus: *mut Il2CppObject,
    pub screen_nav: *mut Il2CppObject,
    pub active_screen: *mut Il2CppObject,
    pub edit_root: *mut Il2CppObject,
    pub current_file: *mut Il2CppObject,
    pub engine: *mut Il2CppObject,
    pub context: *mut Il2CppObject,
    pub token: String,
}

pub fn ensure_background(a: &Il2CppApi) {
    if !BG_INITIALIZED.swap(true, Ordering::SeqCst) {
        if let Ok(cls) = a.find_class("VRoid.Studio", "VRoid.Studio.Util.RunInBackgroundUtil") {
            let _ = a.invoke_static(cls, "Enable", &[]);
        }
        if let Ok(cls) = a.find_class("VRoid.UI", "VRoid.UI.Util.RunInBackgroundUtil") {
            let _ = a.invoke_static(cls, "IncrementCount", &[]);
        }
    }
    if let Ok(app_cls) = a.find_class("UnityEngine.CoreModule", "UnityEngine.Application") {
        let mut t: u8 = 1;
        let _ = a.invoke_static(
            app_cls,
            "set_runInBackground",
            &[&mut t as *mut u8 as *mut c_void],
        );
        if VROID_PERSISTENT_DATA_DIR.get().is_none() {
            if let Ok(s) = a.invoke_static(app_cls, "get_persistentDataPath", &[]) {
                if let Some(path_str) = a.read_string(s) {
                    let trimmed = path_str.trim();
                    if !trimmed.is_empty() {
                        let _ = VROID_PERSISTENT_DATA_DIR.set(std::path::PathBuf::from(trimmed));
                    }
                }
            }
        }
    }
}

pub fn find_avatar_editor(a: &Il2CppApi) -> Result<*mut Il2CppObject> {
    let cached = crate::last_avatar_editor();
    if !cached.is_null() {
        return Ok(cached);
    }
    let ae_cls = a.find_class("VRoidStudio", "VRoidStudio.GUI.AvatarEditor.AvatarEditor")?;
    let sys_ty = a.system_type(ae_cls)?;
    let res_cls = a.find_class("UnityEngine.CoreModule", "UnityEngine.Resources")?;
    let arr = a.invoke_static(res_cls, "FindObjectsOfTypeAll", &[sys_ty as *mut c_void])?;
    let list = a.read_ref_array(arr);
    for obj in list {
        if !obj.is_null() {
            crate::set_last_avatar_editor(obj);
            return Ok(obj);
        }
    }
    bail!("NOT_READY: AvatarEditor MonoBehaviour not initialized yet")
}

pub fn find_main_vm(a: &Il2CppApi) -> Result<(*mut Il2CppObject, *mut Il2CppObject)> {
    ensure_background(a);
    let ae = find_avatar_editor(a)?;
    let main_vm = a.get_field_ptr(ae, "_viewModel")?;
    if main_vm.is_null() {
        bail!("NOT_READY: MainViewModel is still null on AvatarEditor");
    }
    Ok((ae, main_vm))
}

pub fn find_screen_of_type(
    a: &Il2CppApi,
    screen_nav: *mut Il2CppObject,
    target_full_name: &str,
) -> Result<*mut Il2CppObject> {
    if screen_nav.is_null() {
        return Ok(ptr::null_mut());
    }
    if let Ok(active) = a.get_obj(screen_nav, "ActiveScreen") {
        if !active.is_null() && a.obj_full_name(active) == target_full_name {
            return Ok(active);
        }
    }
    if let Ok(screens_col) = a.get_field_ptr(screen_nav, "_screens") {
        if let Ok(items) = a.enumerate(screens_col) {
            for item in items.into_iter().rev() {
                if !item.is_null() && a.obj_full_name(item) == target_full_name {
                    return Ok(item);
                }
            }
        }
    }
    Ok(ptr::null_mut())
}

pub fn resolve_live_model(a: &Il2CppApi, expected_token: Option<&str>) -> Result<LiveModel> {
    let (avatar_editor, main_vm) = find_main_vm(a)?;
    let main_model = a.get_field_ptr(main_vm, "_mainModel")?;
    let global_bus = a.get_obj(main_vm, "GlobalBus")?;
    let screen_nav = a.get_obj(global_bus, "ScreenNavigation")?;
    let active_screen = a.get_obj(screen_nav, "ActiveScreen").unwrap_or(ptr::null_mut());

    let current_file = a.get_field_ptr(main_model, "currentFile")?;
    if current_file.is_null() {
        bail!("NO_MODEL: VRoid Studio is on the Start Screen (CLI: 'create', 'open', or 'open-start-model'; MCP: 'vrm_create_avatar', 'vrm_open', or 'vrm_open_start_model')");
    }
    let engine = a.get_field_ptr(current_file, "engine")?;
    if engine.is_null() || a.get_bool(engine, "Disposed").unwrap_or(false) {
        bail!("MODEL_DISPOSED: active engine is disposed");
    }

    let edit_root = find_screen_of_type(a, screen_nav, "VRoid.Studio.EditRootScreen.ViewModel")?;
    if edit_root.is_null() {
        bail!("MODEL_LOADING: EditRootScreen.ViewModel is not active yet");
    }
    let root_engine = a.get_field_ptr(edit_root, "_engineModel")?;
    if root_engine != engine {
        bail!("MODEL_LOADING: EditRootScreen engine mismatch while loading");
    }

    let engine_addr = engine as usize as u64;
    let prev = LAST_ENGINE_PTR.swap(engine_addr, Ordering::SeqCst);
    let gen = if prev != engine_addr {
        GENERATION.fetch_add(1, Ordering::SeqCst) + 1
    } else {
        GENERATION.load(Ordering::SeqCst)
    };
    let token = format!("mdl-{}-{gen}", std::process::id());

    if let Some(exp) = expected_token {
        if !exp.is_empty() && exp != "*" && exp != token {
            bail!("STALE_MODEL: expected '{exp}', current is '{token}'");
        }
    }

    let context = a.get_obj(engine, "Context")?;
    Ok(LiveModel {
        avatar_editor,
        main_vm,
        main_model,
        global_bus,
        screen_nav,
        active_screen,
        edit_root,
        current_file,
        engine,
        context,
        token,
    })
}

pub fn check_expected_token(params: &Value) -> Option<&str> {
    params.get("expected_model").and_then(|v| v.as_str())
}

pub fn ensure_edit_screen(a: &Il2CppApi, m: &LiveModel) -> Result<()> {
    let photo = a.get_field_ptr(m.edit_root, "obsoleteLegacyPhotoBoothViewModel")?;
    if !photo.is_null() && a.get_bool(photo, "IsActive").unwrap_or(false) {
        bail!("PHOTO_OR_EXPORT_ACTIVE: return to edit mode first (set_preview_mode mode='edit')");
    }
    Ok(())
}

pub fn selector_for_area(
    a: &Il2CppApi,
    edit_root: *mut Il2CppObject,
    area: &str,
) -> Result<*mut Il2CppObject> {
    let editor_getter = match area.to_ascii_lowercase().as_str() {
        "face" | "faceeditor" => "FaceEditor",
        "body" | "bodyeditor" => "BodyEditor",
        "hair" | "hairstyle" | "haireditor" => "HairEditor",
        "clothing" | "outfit" | "clothingeditor" => "ClothingEditor",
        _ => bail!("UNKNOWN_AREA: '{area}' (expected face, body, hair, or clothing)"),
    };
    let editor = a.get_obj(edit_root, editor_getter)?;
    a.get_obj(editor, "PresetsSelector")
}

pub fn walk_categories(
    a: &Il2CppApi,
    selector: *mut Il2CppObject,
) -> Result<Vec<*mut Il2CppObject>> {
    let root = a.get_obj(selector, "Categories")?;
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    fn visit(
        a: &Il2CppApi,
        cat: *mut Il2CppObject,
        seen: &mut std::collections::HashSet<usize>,
        out: &mut Vec<*mut Il2CppObject>,
    ) -> Result<()> {
        if cat.is_null() || !seen.insert(cat as usize) {
            return Ok(());
        }
        out.push(cat);
        let children = a.get_obj(cat, "Children")?;
        for c in a.enumerate(children)? {
            visit(a, c, seen, out)?;
        }
        Ok(())
    }
    visit(a, root, &mut seen, &mut out)?;
    Ok(out)
}

pub fn edit_mode_name(mode: i32) -> &'static str {
    match mode {
        0 => "face",
        1 => "hair",
        2 => "body",
        3 => "clothing",
        4 => "accessory",
        5 => "look",
        _ => "unknown",
    }
}

pub fn is_model_busy(a: &Il2CppApi, m: &LiveModel) -> bool {
    let updating = a
        .get_field_ptr(m.main_vm, "_editModelTransform")
        .ok()
        .filter(|p| !p.is_null())
        .and_then(|t| a.get_bool(t, "IsUpdatingModel").ok())
        .unwrap_or(false);
    let cmd_busy = !a.get_bool(m.context, "IsCommandExecutable").unwrap_or(true);
    let presets_loading = ["face", "body", "hair", "clothing"].iter().any(|area| {
        selector_for_area(a, m.edit_root, area)
            .and_then(|sel| a.get_bool(sel, "IsLoading"))
            .unwrap_or(false)
    });
    updating || cmd_busy || presets_loading
}

pub fn wait_until_settled(min_frames: u64, timeout: Duration) -> Result<()> {
    let start_frame = crate::frame_count();
    let deadline = Instant::now() + timeout;
    loop {
        let (ready, last_diag) = crate::run_on_main_thread(|a| {
            let m = match resolve_live_model(a, None) {
                Ok(m) => m,
                Err(e) => return Ok((false, format!("resolve_err={e}"))),
            };
            let updating = a
                .get_field_ptr(m.main_vm, "_editModelTransform")
                .ok()
                .filter(|p| !p.is_null())
                .and_then(|t| a.get_bool(t, "IsUpdatingModel").ok())
                .unwrap_or(false);
            let cmd_busy = !a.get_bool(m.context, "IsCommandExecutable").unwrap_or(true);
            let presets_loading = ["face", "body", "hair", "clothing"].iter().any(|area| {
                selector_for_area(a, m.edit_root, area)
                    .and_then(|sel| a.get_bool(sel, "IsLoading"))
                    .unwrap_or(false)
            });
            let busy = updating || cmd_busy || presets_loading;
            Ok((
                !busy,
                format!("updating={updating},cmd_busy={cmd_busy},presets_loading={presets_loading}"),
            ))
        })?;
        let f_delta = crate::frame_count().saturating_sub(start_frame);
        if ready && f_delta >= min_frames {
            return Ok(());
        }
        if Instant::now() >= deadline {
            bail!(
                "TIMEOUT_WAITING_FOR_MODEL_SETTLE after {:?} (frame_delta={f_delta}, {last_diag})",
                timeout
            );
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

pub fn wait_for_task(task_handle: GcHandle, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        let status = crate::run_on_main_thread(|a| {
            let task = task_handle.target();
            if task.is_null() {
                bail!("Task GC target became null");
            }
            let done = a.get_bool(task, "IsCompleted")?;
            if !done {
                return Ok(None);
            }
            let faulted = a.get_bool(task, "IsFaulted").unwrap_or(false);
            let canceled = a.get_bool(task, "IsCanceled").unwrap_or(false);
            if faulted {
                let exc = a.get_obj(task, "Exception").unwrap_or(ptr::null_mut());
                return Ok(Some(Err(anyhow!(
                    "Task faulted: {}",
                    a.format_exception(exc)
                ))));
            }
            if canceled {
                return Ok(Some(Err(anyhow!("Task was canceled"))));
            }
            Ok(Some(Ok(())))
        })?;
        if let Some(res) = status {
            return res;
        }
        if Instant::now() >= deadline {
            bail!("Task timed out after {:?}", timeout);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

pub fn get_status() -> Result<Value> {
    crate::run_on_main_thread(|a| {
        let app_cls = a.find_class("UnityEngine.CoreModule", "UnityEngine.Application")?;
        let unity_ver = a
            .invoke_static(app_cls, "get_unityVersion", &[])
            .ok()
            .and_then(|s| a.read_string(s))
            .unwrap_or_default();
        let run_in_bg = a
            .invoke_static(app_cls, "get_runInBackground", &[])
            .and_then(|b| a.unbox::<u8>(b))
            .map(|v| v != 0)
            .unwrap_or(false);
        let focused = a
            .invoke_static(app_cls, "get_isFocused", &[])
            .and_then(|b| a.unbox::<u8>(b))
            .map(|v| v != 0)
            .unwrap_or(false);

        let (_, main_vm) = match find_main_vm(a) {
            Ok(pair) => pair,
            Err(e) => {
                return Ok(json!({
                    "pid": std::process::id(),
                    "unity_version": unity_ver,
                    "frame": crate::frame_count(),
                    "run_in_background": run_in_bg,
                    "focused": focused,
                    "model_ready": false,
                    "reason": e.to_string(),
                }));
            }
        };

        let global_bus = a.get_obj(main_vm, "GlobalBus").unwrap_or(ptr::null_mut());
        let screen_nav = if !global_bus.is_null() {
            a.get_obj(global_bus, "ScreenNavigation")
                .unwrap_or(ptr::null_mut())
        } else {
            ptr::null_mut()
        };
        let active_screen_name = if !screen_nav.is_null() {
            a.get_obj(screen_nav, "ActiveScreen")
                .map(|s| a.obj_full_name(s))
                .unwrap_or_else(|_| "none".into())
        } else {
            "none".into()
        };

        match resolve_live_model(a, None) {
            Ok(m) => {
                let updating = a
                    .get_field_ptr(m.main_vm, "_editModelTransform")
                    .ok()
                    .filter(|p| !p.is_null())
                    .and_then(|t| a.get_bool(t, "IsUpdatingModel").ok())
                    .unwrap_or(false);
                let cmd_busy = !a.get_bool(m.context, "IsCommandExecutable").unwrap_or(true);
                let presets_loading = ["face", "body", "hair", "clothing"].iter().any(|area| {
                    selector_for_area(a, m.edit_root, area)
                        .and_then(|sel| a.get_bool(sel, "IsLoading"))
                        .unwrap_or(false)
                });
                let photo = a
                    .get_field_ptr(m.edit_root, "obsoleteLegacyPhotoBoothViewModel")
                    .unwrap_or(ptr::null_mut());
                let photo_active = !photo.is_null() && a.get_bool(photo, "IsActive").unwrap_or(false);
                let edit_mode = a.get_i32(m.edit_root, "EditMode").unwrap_or(0);
                let can_undo = a.get_bool(m.edit_root, "GetCanUndo").unwrap_or(false);
                let can_redo = a.get_bool(m.edit_root, "GetCanRedo").unwrap_or(false);
                let mah = a.get_obj(m.main_vm, "ActionHandler").unwrap_or(ptr::null_mut());
                let is_unsaved = !mah.is_null() && a.get_bool(mah, "IsUnSaved").unwrap_or(false);
                let mut file_path = a
                    .get_field_ptr(m.current_file, "path")
                    .ok()
                    .and_then(|s| a.read_string(s))
                    .unwrap_or_default();
                if file_path.is_empty() {
                    if let Ok(last) = LAST_SAVED_PATH.lock() {
                        file_path = last.clone();
                    }
                }
                let height_cm = a
                    .get_obj(m.edit_root, "BodyEditor")
                    .and_then(|be| a.get_obj(be, "BodyHeight"))
                    .and_then(|bh| a.get_f32(bh, "GetBodyHeight"))
                    .map(|m_val| (m_val * 100.0 * 100.0).round() / 100.0)
                    .ok();

                Ok(json!({
                    "pid": std::process::id(),
                    "unity_version": unity_ver,
                    "frame": crate::frame_count(),
                    "run_in_background": run_in_bg,
                    "focused": focused,
                    "active_screen": active_screen_name,
                    "model_ready": !updating && !cmd_busy && !presets_loading,
                    "model_open": true,
                    "model_token": m.token,
                    "edit_mode": edit_mode_name(edit_mode),
                    "updating": updating,
                    "presets_loading": presets_loading,
                    "command_busy": cmd_busy,
                    "photo_active": photo_active,
                    "can_undo": can_undo,
                    "can_redo": can_redo,
                    "is_unsaved": is_unsaved,
                    "current_file": file_path,
                    "height_cm": height_cm,
                }))
            }
            Err(e) => Ok(json!({
                "pid": std::process::id(),
                "unity_version": unity_ver,
                "frame": crate::frame_count(),
                "run_in_background": run_in_bg,
                "focused": focused,
                "active_screen": active_screen_name,
                "model_ready": false,
                "model_open": false,
                "reason": e.to_string(),
            })),
        }
    })
}

pub fn list_start_models() -> Result<Value> {
    crate::run_on_main_thread(|a| {
        let (_, main_vm) = find_main_vm(a)?;
        let global_bus = a.get_obj(main_vm, "GlobalBus")?;
        let screen_nav = a.get_obj(global_bus, "ScreenNavigation")?;
        let start_vm = find_screen_of_type(a, screen_nav, "VRoid.Studio.StartScreen.ViewModel")?;
        if start_vm.is_null() {
            bail!("NOT_ON_START_SCREEN: StartScreen.ViewModel is not active");
        }
        let mut models = Vec::new();
        for (group, getter) in [
            ("recent", "ModelItemDataSources"),
            ("sample", "SampleModelItemDataSources"),
            ("old", "OldModelItemDataSources"),
        ] {
            let col = a.get_obj(start_vm, getter)?;
            for (idx, item) in a.enumerate(col)?.into_iter().enumerate() {
                if item.is_null()
                    || a.obj_full_name(item)
                        != "VRoid.Studio.StartScreen.View.ModelSelectItemViewModel"
                {
                    continue;
                }
                let name = a.get_string(item, "Name")?.unwrap_or_default();
                let path = a.get_string(item, "Path")?.filter(|s| !s.is_empty());
                let downloaded = a.get_field_val::<u8>(item, "isDownloaded").unwrap_or(1) != 0;
                models.push(json!({
                    "group": group,
                    "index": idx,
                    "name": name,
                    "path": path,
                    "downloaded": downloaded,
                }));
            }
        }
        Ok(json!({ "count": models.len(), "models": models }))
    })
}

pub fn open_start_model(params: &Value) -> Result<Value> {
    let target_name = params
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let target_group = params
        .get("group")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let target_index = params.get("index").and_then(|v| v.as_u64()).map(|n| n as usize);
    let force = params.get("force").and_then(|v| v.as_bool()).unwrap_or(false);

    if target_name.is_empty() && target_index.is_none() {
        bail!("Provide 'name' or 'index' to open_start_model");
    }

    let picked = crate::run_on_main_thread(|a| {
        let (_, main_vm) = find_main_vm(a)?;
        close_current_file_if_open(a, main_vm, force)?;
        let global_bus = a.get_obj(main_vm, "GlobalBus")?;
        let screen_nav = a.get_obj(global_bus, "ScreenNavigation")?;
        let start_vm = find_screen_of_type(a, screen_nav, "VRoid.Studio.StartScreen.ViewModel")?;
        if start_vm.is_null() {
            bail!("NOT_ON_START_SCREEN");
        }
        let mut candidates = Vec::new();
        for (group, getter) in [
            ("recent", "ModelItemDataSources"),
            ("sample", "SampleModelItemDataSources"),
            ("old", "OldModelItemDataSources"),
        ] {
            if let Some(ref g) = target_group {
                if !g.eq_ignore_ascii_case(group) {
                    continue;
                }
            }
            let col = a.get_obj(start_vm, getter)?;
            for (idx, item) in a.enumerate(col)?.into_iter().enumerate() {
                if item.is_null()
                    || a.obj_full_name(item)
                        != "VRoid.Studio.StartScreen.View.ModelSelectItemViewModel"
                {
                    continue;
                }
                let name = a.get_string(item, "Name")?.unwrap_or_default();
                let matches = if let Some(ti) = target_index {
                    idx == ti && (target_name.is_empty() || name == target_name)
                } else {
                    name == target_name
                };
                if matches {
                    candidates.push((item, group.to_string(), name));
                }
            }
        }
        if candidates.is_empty() {
            bail!("START_MODEL_NOT_FOUND");
        }
        if candidates.len() > 1 {
            bail!("AMBIGUOUS_START_MODEL: specify 'group' (recent/sample/old) or 'index'");
        }
        let (item, grp, nm) = &candidates[0];
        a.invoke(*item, "OnClickItemDelegate", &[])?;
        Ok((grp.clone(), nm.clone()))
    })?;

    wait_until_settled(3, Duration::from_secs(60))?;
    let st = get_status()?;
    Ok(json!({
        "opened": true,
        "group": picked.0,
        "name": picked.1,
        "model_token": st.get("model_token"),
    }))
}

fn vroid_data_dir() -> Option<std::path::PathBuf> {
    if let Some(live) = VROID_PERSISTENT_DATA_DIR.get() {
        return Some(live.clone());
    }
    #[cfg(windows)]
    {
        std::env::var("USERPROFILE").ok().map(|u| {
            Path::new(&u)
                .join("AppData")
                .join("LocalLow")
                .join("pixiv")
                .join("VRoid Studio")
        })
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var("HOME").ok().map(|h| {
            Path::new(&h)
                .join("Library")
                .join("Application Support")
                .join("pixiv")
                .join("VRoid Studio")
        })
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        std::env::var("HOME").ok().map(|h| {
            Path::new(&h)
                .join(".config")
                .join("unity3d")
                .join("pixiv")
                .join("VRoid Studio")
        })
    }
}

fn file_access_history_path() -> Option<std::path::PathBuf> {
    vroid_data_dir().map(|d| d.join("file_access_history.json"))
}

fn snapshot_history_file() -> Option<(std::path::PathBuf, Vec<u8>)> {
    let p = file_access_history_path()?;
    let bytes = std::fs::read(&p).ok()?;
    Some((p, bytes))
}

fn close_current_file_if_open(a: &Il2CppApi, main_vm: *mut Il2CppObject, force: bool) -> Result<()> {
    let main_model = a.get_field_ptr(main_vm, "_mainModel")?;
    let current = a.get_field_ptr(main_model, "currentFile")?;
    if current.is_null() {
        return Ok(());
    }
    if !force {
        bail!("MODEL_ALREADY_OPEN: pass force=true to discard/close the currently open model first");
    }
    let mah = a.get_obj(main_vm, "ActionHandler").unwrap_or(ptr::null_mut());
    if !mah.is_null() {
        let _ = a.set_bool(mah, "IsUnSaved", false);
    }
    let global_bus = a.get_obj(main_vm, "GlobalBus")?;
    let screen_nav = a.get_obj(global_bus, "ScreenNavigation")?;
    // Pop child sub-screens ABOVE EditRootScreen.ViewModel (such as PhotoBoothScreen / VRMExportScreen),
    // then call `EditRootScreen.ViewModel.BackToModelSelect()` which both deinitializes currentFile AND
    // pushes StartScreen.ViewModel back onto ScreenNavigation so subsequent create/open works seamlessly!
    for _ in 0..8 {
        let Ok(active) = a.get_obj(screen_nav, "ActiveScreen") else {
            break;
        };
        if active.is_null() {
            break;
        }
        let full_name = a.obj_full_name(active);
        if full_name == "VRoid.Studio.EditRootScreen.ViewModel"
            || full_name == "VRoid.Studio.StartScreen.ViewModel"
        {
            break;
        }
        let mut verify_caller: u8 = 0;
        if a.invoke(
            screen_nav,
            "Pop",
            &[
                active as *mut c_void,
                &mut verify_caller as *mut u8 as *mut c_void,
            ],
        )
        .is_err()
        {
            break;
        }
    }
    let edit_root = find_screen_of_type(a, screen_nav, "VRoid.Studio.EditRootScreen.ViewModel")
        .unwrap_or(ptr::null_mut());
    if !edit_root.is_null() && a.has_method(edit_root, "BackToModelSelect", 0) {
        a.invoke(edit_root, "BackToModelSelect", &[])?;
    } else {
        a.invoke(main_vm, "DeinitializeCurrentFile", &[])?;
    }
    LAST_ENGINE_PTR.store(0, Ordering::SeqCst);
    GENERATION.fetch_add(1, Ordering::SeqCst);
    Ok(())
}

fn ensure_closed_across_frames(force: bool) -> Result<bool> {
    let closed_any = crate::run_on_main_thread(|a| {
        let (_, main_vm) = find_main_vm(a)?;
        let main_model = a.get_field_ptr(main_vm, "_mainModel")?;
        let had_file = !a.get_field_ptr(main_model, "currentFile")?.is_null();
        if had_file {
            close_current_file_if_open(a, main_vm, force)?;
        }
        Ok(had_file)
    })?;
    if closed_any {
        // Wait until currentFile is null and StartScreen.ViewModel is active again (plus 3 frames)
        let deadline = Instant::now() + Duration::from_secs(15);
        let start_f = crate::frame_count();
        loop {
            let back_on_start = crate::run_on_main_thread(|a| {
                let (_, main_vm) = find_main_vm(a)?;
                let main_model = a.get_field_ptr(main_vm, "_mainModel")?;
                if !a.get_field_ptr(main_model, "currentFile")?.is_null() {
                    return Ok(false);
                }
                let global_bus = a.get_obj(main_vm, "GlobalBus")?;
                let screen_nav = a.get_obj(global_bus, "ScreenNavigation")?;
                let start_vm =
                    find_screen_of_type(a, screen_nav, "VRoid.Studio.StartScreen.ViewModel")?;
                Ok(!start_vm.is_null())
            })
            .unwrap_or(false);
            if back_on_start && crate::frame_count().saturating_sub(start_f) >= 3 {
                break;
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
    Ok(closed_any)
}

pub fn close_model(params: &Value) -> Result<Value> {
    let force = params.get("force").and_then(|v| v.as_bool()).unwrap_or(true);
    let was_open = ensure_closed_across_frames(force)?;
    if let Ok(mut last) = LAST_SAVED_PATH.lock() {
        last.clear();
    }
    Ok(json!({
        "ok": true,
        "closed": was_open,
    }))
}

pub fn create_avatar(params: &Value) -> Result<Value> {
    let raw_variant = params
        .get("variant")
        .or_else(|| params.get("gender"))
        .and_then(|v| v.as_str())
        .unwrap_or("female");
    let (preset_pattern, variant) = match raw_variant.to_ascii_lowercase().as_str() {
        "f" | "f00" | "female" | "fem" | "feminine" => ("Preset_F", "F00"),
        "m" | "m00" | "male" | "masc" | "masculine" => ("Preset_M", "M00"),
        other => bail!("UNSUPPORTED_VARIANT '{other}' (expected 'female'/'F00' or 'male'/'M00')"),
    };
    let force = params.get("force").and_then(|v| v.as_bool()).unwrap_or(true);

    ensure_closed_across_frames(force)?;

    crate::run_on_main_thread(|a| {
        let (_, main_vm) = find_main_vm(a)?;
        let s_pat = a.new_string(preset_pattern);
        let s_var = a.new_string(variant);
        a.invoke(
            main_vm,
            "InitializeCurrentFileAndMoveToEditRoot",
            &[s_pat as *mut c_void, s_var as *mut c_void],
        )?;
        Ok(())
    })?;

    if let Ok(mut last) = LAST_SAVED_PATH.lock() {
        last.clear();
    }
    wait_until_settled(4, Duration::from_secs(60))?;
    let st = get_status()?;
    Ok(json!({
        "created": true,
        "variant": variant,
        "preset_pattern": preset_pattern,
        "model_token": st.get("model_token"),
        "height_cm": st.get("height_cm"),
    }))
}

pub fn open_vroid(params: &Value) -> Result<Value> {
    let path_str = params
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("Missing 'path' parameter"))?;
    let p = Path::new(path_str);
    if !p.is_file() {
        bail!("FILE_NOT_FOUND: '{}'", p.display());
    }
    let abs_path = std::fs::canonicalize(p)
        .unwrap_or_else(|_| p.to_path_buf())
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .to_string();
    let force = params.get("force").and_then(|v| v.as_bool()).unwrap_or(true);
    let track_recent = params
        .get("track_recent")
        .and_then(|v| v.as_bool())
        .unwrap_or_else(|| !vrm_protocol::is_ephemeral_path(&abs_path));

    ensure_closed_across_frames(force)?;

    let hist_snap = if !track_recent {
        snapshot_history_file()
    } else {
        None
    };

    let task = crate::run_on_main_thread(|a| {
        let (_, main_vm) = find_main_vm(a)?;
        let s_path = a.new_string(&abs_path);
        let mut dont_set_path: u8 = if track_recent { 0 } else { 1 };
        let mut from_xroid: u8 = 0;
        let t = a.invoke(
            main_vm,
            "ImportFileAndMoveToEditRoot",
            &[
                s_path as *mut c_void,
                &mut dont_set_path as *mut u8 as *mut c_void,
                &mut from_xroid as *mut u8 as *mut c_void,
            ],
        )?;
        GcHandle::new(t)
    })?;

    wait_for_task(task, Duration::from_secs(90))?;
    wait_until_settled(4, Duration::from_secs(60))?;
    if let Some((hp, bytes)) = hist_snap {
        let _ = std::fs::write(hp, bytes);
    }
    if let Ok(mut last) = LAST_SAVED_PATH.lock() {
        *last = abs_path.clone();
    }
    let st = get_status()?;
    Ok(json!({
        "opened": true,
        "path": abs_path,
        "tracked_in_recent": track_recent,
        "model_token": st.get("model_token"),
        "height_cm": st.get("height_cm"),
    }))
}

pub fn save_vroid(params: &Value) -> Result<Value> {
    let expected = check_expected_token(params).map(|s| s.to_string());
    let overwrite = params
        .get("overwrite")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let raw_path = params.get("path").and_then(|v| v.as_str());

    let res = crate::run_on_main_thread(|a| {
        let m = resolve_live_model(a, expected.as_deref())?;
        ensure_edit_screen(a, &m)?;

        let target_path = if let Some(rp) = raw_path {
            let mut pb = Path::new(rp).to_path_buf();
            if pb.extension().is_none() {
                pb.set_extension("vroid");
            }
            if pb.is_relative() {
                pb = std::env::current_dir()?.join(pb);
            }
            pb
        } else {
            let mut cur = a
                .get_field_ptr(m.current_file, "path")
                .ok()
                .and_then(|s| a.read_string(s))
                .unwrap_or_default();
            if cur.is_empty() {
                if let Ok(last) = LAST_SAVED_PATH.lock() {
                    cur = last.clone();
                }
            }
            if cur.is_empty() {
                bail!("PATH_REQUIRED: current model has not been saved yet; pass an explicit .vroid 'path'");
            }
            Path::new(&cur).to_path_buf()
        };

        if target_path.exists() && !overwrite {
            bail!(
                "FILE_EXISTS: '{}' already exists (pass overwrite=true to overwrite)",
                target_path.display()
            );
        }
        if let Some(parent) = target_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let clean_path = target_path
            .to_string_lossy()
            .trim_start_matches(r"\\?\")
            .to_string();

        let track_recent = params
            .get("track_recent")
            .and_then(|v| v.as_bool())
            .unwrap_or_else(|| !vrm_protocol::is_ephemeral_path(&clean_path));
        let hist_snap = if !track_recent {
            snapshot_history_file()
        } else {
            None
        };

        let handler = a.get_obj(m.main_vm, "ActionHandler")?;
        let s_path = a.new_string(&clean_path);
        let mut need_access: u8 = if track_recent { 1 } else { 0 };
        let ok_box = a.invoke(
            handler,
            "SaveSync",
            &[
                s_path as *mut c_void,
                &mut need_access as *mut u8 as *mut c_void,
            ],
        )?;
        let ok = a.unbox::<u8>(ok_box)? != 0;
        if !ok {
            bail!("SAVE_FAILED: VRoid ActionHandler.SaveSync returned false for '{clean_path}'");
        }
        if track_recent {
            let _ = a.set_field_ptr(m.current_file, "path", s_path);
        } else if let Some((hp, bytes)) = hist_snap {
            let _ = std::fs::write(hp, bytes);
        }
        let _ = a.set_bool(handler, "IsUnSaved", false);
        let _ = a.invoke(handler, "UpdateWindowTitle", &[]);
        if let Ok(mut last) = LAST_SAVED_PATH.lock() {
            *last = clean_path.clone();
        }
        let bytes = std::fs::metadata(&clean_path).map(|md| md.len()).unwrap_or(0);
        Ok(json!({
            "saved": true,
            "path": clean_path,
            "bytes": bytes,
            "tracked_in_recent": track_recent,
            "model_token": m.token,
        }))
    })?;
    Ok(res)
}

pub fn clean_recent_models(params: &Value) -> Result<Value> {
    let clear_all = params
        .get("clear_all")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let remove_missing = params
        .get("remove_missing")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let remove_temp = params
        .get("remove_temp")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let pattern = params
        .get("pattern")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase());

    let should_remove = |p: &str| -> bool {
        if clear_all {
            return true;
        }
        if remove_missing && !Path::new(p).is_file() {
            return true;
        }
        if remove_temp && vrm_protocol::is_ephemeral_path(p) {
            return true;
        }
        if let Some(ref pat) = pattern {
            if p.to_ascii_lowercase().contains(pat) {
                return true;
            }
        }
        false
    };

    let mut removed_paths = Vec::new();
    let mut kept_paths = Vec::new();
    if let Some(hp) = file_access_history_path() {
        if let Ok(txt) = std::fs::read_to_string(&hp) {
            let clean_txt = txt.trim_start_matches('\u{feff}');
            if let Ok(val) = serde_json::from_str::<Value>(clean_txt) {
                if let Some(arr) = val.get("Paths").and_then(|v| v.as_array()) {
                    for item in arr {
                        if let Some(s) = item.as_str() {
                            if should_remove(s) {
                                removed_paths.push(s.to_string());
                            } else {
                                kept_paths.push(s.to_string());
                            }
                        }
                    }
                    let new_json = serde_json::to_string(&json!({ "Paths": kept_paths }))?;
                    let _ = std::fs::write(&hp, new_json.as_bytes());
                }
            }
        }
    }

    // Also prune orphan history_temp/<dead_pid> folders
    let mut orphan_temp_dirs = 0usize;
    let my_pid = std::process::id().to_string();
    if let Some(vdir) = vroid_data_dir() {
        let htemp = vdir.join("history_temp");
        if let Ok(rd) = std::fs::read_dir(&htemp) {
            for ent in rd.flatten() {
                if ent.path().is_dir() {
                    let fname = ent.file_name().to_string_lossy().into_owned();
                    if fname != my_pid && std::fs::remove_dir_all(ent.path()).is_ok() {
                        orphan_temp_dirs += 1;
                    }
                }
            }
        }
    }

    // Also remove matching cards live from StartScreen.ViewModel.ModelItemDataSources if on Start Screen!
    let live_removed = crate::run_on_main_thread(|a| {
        let Ok((_, main_vm)) = find_main_vm(a) else {
            return Ok(0usize);
        };
        let global_bus = a.get_obj(main_vm, "GlobalBus")?;
        let screen_nav = a.get_obj(global_bus, "ScreenNavigation")?;
        let start_vm = find_screen_of_type(a, screen_nav, "VRoid.Studio.StartScreen.ViewModel")?;
        if start_vm.is_null() {
            return Ok(0usize);
        }
        let col = a.get_obj(start_vm, "ModelItemDataSources")?;
        if col.is_null() || !a.has_method(col, "RemoveAt", 1) {
            return Ok(0usize);
        }
        let items = a.enumerate(col)?;
        let mut count = 0usize;
        for (idx, item) in items.into_iter().enumerate().rev() {
            if item.is_null()
                || a.obj_full_name(item) != "VRoid.Studio.StartScreen.View.ModelSelectItemViewModel"
            {
                continue;
            }
            let p_opt = a.get_string(item, "Path")?.filter(|s| !s.is_empty());
            if let Some(p_str) = p_opt {
                if should_remove(&p_str) {
                    let mut i_arg = idx as i32;
                    if a.invoke(
                        col,
                        "RemoveAt",
                        &[&mut i_arg as *mut i32 as *mut c_void],
                    )
                    .is_ok()
                    {
                        count += 1;
                    }
                }
            }
        }
        Ok(count)
    })
    .unwrap_or(0);

    Ok(json!({
        "ok": true,
        "removed_count": removed_paths.len(),
        "removed_paths": removed_paths,
        "remaining_count": kept_paths.len(),
        "live_ui_removed": live_removed,
        "orphan_history_temp_cleaned": orphan_temp_dirs,
    }))
}

pub fn history_step(params: &Value, method_name: &str) -> Result<Value> {
    let expected = check_expected_token(params).map(|s| s.to_string());
    let steps = params
        .get("steps")
        .and_then(|v| v.as_u64())
        .unwrap_or(1)
        .clamp(1, 32) as usize;

    let mut completed = 0usize;
    for i in 0..steps {
        let maybe_task = crate::run_on_main_thread(|a| {
            let m = resolve_live_model(a, if i == 0 { expected.as_deref() } else { None })?;
            ensure_edit_screen(a, &m)?;
            let can_method = if method_name == "UndoAsync" {
                "GetCanUndo"
            } else {
                "GetCanRedo"
            };
            if !a.get_bool(m.edit_root, can_method).unwrap_or(false) {
                return Ok(None);
            }
            let task = a.invoke(m.engine, method_name, &[])?;
            Ok(Some(GcHandle::new(task)?))
        })?;

        let Some(task) = maybe_task else {
            break;
        };
        wait_for_task(task, Duration::from_secs(30))?;
        wait_until_settled(2, Duration::from_secs(30))?;
        completed += 1;
    }

    let st = get_status()?;
    Ok(json!({
        "action": if method_name == "UndoAsync" { "undo" } else { "redo" },
        "requested_steps": steps,
        "completed_steps": completed,
        "can_undo": st.get("can_undo"),
        "can_redo": st.get("can_redo"),
        "model_token": st.get("model_token"),
    }))
}

pub fn quit_clean(params: &Value) -> Result<Value> {
    let discard = params
        .get("discard")
        .or_else(|| params.get("discard_unsaved"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let res = crate::run_on_main_thread(|a| {
        let (_, main_vm) = find_main_vm(a)?;
        let mah = a.get_obj(main_vm, "ActionHandler").unwrap_or(ptr::null_mut());
        if !mah.is_null() {
            let unsaved = a.get_bool(mah, "IsUnSaved")?;
            if unsaved && !discard {
                bail!(
                    "UNSAVED_CHANGES: save first or pass discard=true (discard_unsaved=true is also accepted)"
                );
            }
            a.set_bool(mah, "IsUnSaved", false)?;
        }
        let app_cls = a.find_class("UnityEngine.CoreModule", "UnityEngine.Application")?;
        if let Ok(qm0) = a.find_method(app_cls, "Quit", 0) {
            a.invoke_raw(qm0, ptr::null_mut(), &[])?;
        } else {
            a.invoke_static(app_cls, "Quit", &[])?;
        }
        Ok(json!({ "quitting": true }))
    })?;
    #[cfg(windows)]
    {
        let hwnd = crate::unity_hwnd();
        if hwnd != 0 {
            unsafe {
                windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
                    hwnd as windows_sys::Win32::Foundation::HWND,
                    windows_sys::Win32::UI::WindowsAndMessaging::WM_CLOSE,
                    0,
                    0,
                );
            }
        }
    }
    Ok(res)
}

/// Non-destructive IL2CPP symbol health check across VRoid Studio 2.14.0 core assemblies/classes/methods.
pub fn doctor() -> Result<Value> {
    crate::run_on_main_thread(|a| {
        let unity_version = a
            .find_class("UnityEngine.CoreModule", "UnityEngine.Application")
            .ok()
            .and_then(|c| a.invoke_static(c, "get_unityVersion", &[]).ok())
            .and_then(|s| a.read_string(s))
            .unwrap_or_else(|| "unknown".into());

        let checks: &[(&str, &str, Option<(&str, i32)>)] = &[
            ("VRoidStudio", "VRoidStudio.GUI.AvatarEditor.AvatarEditor", Some(("Update", 0))),
            ("VRoid.Studio", "VRoid.Studio.EditRootScreen.ViewModel", None),
            ("VRoid.Studio", "VRoid.Studio.ColorSelection.ViewModel.CategoryColorSelection", None),
            ("VRoidCore", "VRoidCore.Common.SpecificTypes.SharedHairMaterialPath", None),
            ("VRoidCore", "VRoidCore.Editing.History.Command.AdvancedEdit.BeginClothingAdvancedEditCommand", None),
            ("VRoidCore", "VRoidCore.Editing.History.Command.SetBaseColorCommand", None),
            ("VRoidCore", "VRoidCore.Editing.History.Command.SetMaterialColorCommand", None),
            ("VRoidCore", "VRoidCore.Editing.History.Command.SetBaseBoolCommand", None),
            ("VRoidCore", "VRoidCore.Editing.Query.GetMaterialColorQuery", None),
            ("VRoidCore", "VRoidCore.Editing.Query.GetBaseColorQuery", None),
            ("VRoidCore", "VRoidCore.Editing.Query.AdvancedEdit.GetHairMaterialQuery", None),
            ("UnityEngine.CoreModule", "UnityEngine.Application", Some(("Quit", 0))),
            ("UnityEngine.ImageConversionModule", "UnityEngine.ImageConversion", Some(("EncodeToPNG", 1))),
            ("mscorlib", "System.Object", None),
        ];

        let mut symbols = Vec::with_capacity(checks.len());
        let mut missing_count = 0usize;
        for &(asm, full_name, method_spec) in checks {
            let class_res = a.find_class(asm, full_name);
            let (ok, detail) = match class_res {
                Ok(cls) => match method_spec {
                    Some((mname, argc)) => match a.find_method(cls, mname, argc) {
                        Ok(_) => (true, format!("{full_name}::{mname}(argc={argc})")),
                        Err(e) => (false, format!("missing method {mname}(argc={argc}): {e}")),
                    },
                    None => (true, full_name.to_string()),
                },
                Err(e) => (false, format!("missing class: {e}")),
            };
            if !ok {
                missing_count += 1;
            }
            symbols.push(json!({
                "assembly": asm,
                "class": full_name,
                "method": method_spec.map(|(m, argc)| format!("{m}/{argc}")),
                "ok": ok,
                "detail": detail,
            }));
        }

        #[cfg(windows)]
        let hwnd_hooked = crate::unity_hwnd() != 0;
        #[cfg(not(windows))]
        let hwnd_hooked = crate::is_main_loop_hooked();

        Ok(json!({
            "ok": missing_count == 0,
            "pid": std::process::id(),
            "platform": std::env::consts::OS,
            "protocol_version": vrm_protocol::PROTOCOL_VERSION,
            "unity_version": unity_version,
            "frame": crate::frame_count(),
            "unity_hwnd_hooked": hwnd_hooked,
            "main_loop_hooked": crate::is_main_loop_hooked(),
            "checked_count": checks.len(),
            "missing_count": missing_count,
            "symbols": symbols,
        }))
    })
}
