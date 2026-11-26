use crate::il2cpp::{GcHandle, Il2CppApi, Il2CppObject};
use crate::ops::state::{
    check_expected_token, ensure_edit_screen, resolve_live_model, selector_for_area,
    wait_for_task, wait_until_settled, walk_categories, LiveModel,
};
use anyhow::{anyhow, bail, Result};
use base64::Engine as _;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::path::Path;
use std::ptr;
use std::sync::Mutex;
use std::time::Duration;

static GET_OBJ_TEX2D_MI: Mutex<Option<GcHandle>> = Mutex::new(None);

pub struct PresetItem {
    pub vm: *mut Il2CppObject,
    pub id: String,
    pub area: String,
    pub category: String,
    pub category_name: String,
    pub index_in_cat: usize,
    pub label: String,
    pub description: Option<String>,
    pub resource_name: Option<String>,
    pub is_clear: bool,
    pub is_custom: bool,
    pub is_owned: bool,
    pub is_selected: bool,
}

fn is_clear_preset_keyword(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "none" | "clear" | "empty" | "off" | "remove" | "无" | "なし"
    )
}

fn preset_category_hint(preset_id: &str) -> Option<&str> {
    preset_id.split('/').nth(1).filter(|s| !s.is_empty())
}

fn collect_presets_in_area(
    a: &Il2CppApi,
    m: &LiveModel,
    area: &str,
    include_custom_scan: bool,
) -> Result<Vec<PresetItem>> {
    let norm_area = match area.to_ascii_lowercase().as_str() {
        "face" | "faceeditor" => "face",
        "body" | "bodyeditor" => "body",
        "hair" | "hairstyle" | "haireditor" => "hair",
        "clothing" | "outfit" | "clothingeditor" => "clothing",
        other => bail!("UNKNOWN_PRESET_AREA '{other}' (expected face, body, hair, or clothing)"),
    };
    let selector = selector_for_area(a, m.edit_root, norm_area)?;
    let cats = walk_categories(a, selector)?;
    let mut out = Vec::new();

    for cat in cats {
        let pc = if a.has_method(cat, "get_PresetCategoryViewModel", 0) {
            a.get_obj(cat, "PresetCategoryViewModel")?
        } else if a.has_method(cat, "get_PresetOptions", 0) {
            cat
        } else {
            ptr::null_mut()
        };
        if pc.is_null() {
            continue;
        }
        let tkey = a.get_string(cat, "TranslationKey")?.unwrap_or_default();
        let cat_short = tkey.rsplit('.').next().unwrap_or(&tkey).to_string();
        let cat_name = a
            .get_string(cat, "Name")?
            .unwrap_or_else(|| cat_short.clone());

        let mut options = a.enumerate(a.get_obj(pc, "PresetOptions")?)?;
        if a.has_method(pc, "get_CustomItemOptions", 0) {
            let mut custom_col = a.get_obj(pc, "CustomItemOptions")?;
            if custom_col.is_null() && include_custom_scan {
                let _ = a.invoke(selector, "set_SelectedCategory", &[cat as *mut c_void]);
                custom_col = a.get_obj(pc, "CustomItemOptions").unwrap_or(ptr::null_mut());
            }
            if !custom_col.is_null() {
                if let Ok(extra) = a.enumerate(custom_col) {
                    options.extend(extra);
                }
            }
        }

        let mut idx_counter = 0usize;
        for opt in options {
            if opt.is_null() {
                continue;
            }
            let cls_name = a.obj_class_name(opt);
            match cls_name.as_str() {
                "ClearOptionViewModel" => {
                    out.push(PresetItem {
                        vm: opt,
                        id: format!("{norm_area}/{cat_short}/none"),
                        area: norm_area.to_string(),
                        category: cat_short.clone(),
                        category_name: cat_name.clone(),
                        index_in_cat: idx_counter,
                        label: "(Clear / None)".into(),
                        description: Some("Remove / clear item in this slot".into()),
                        resource_name: None,
                        is_clear: true,
                        is_custom: false,
                        is_owned: true,
                        is_selected: false,
                    });
                    idx_counter += 1;
                }
                "CustomItemOptionViewModel" => {
                    let fm = a.get_field_ptr(opt, "_model")?;
                    let tg_id = a
                        .get_string(fm, "TransferableGroupId")?
                        .unwrap_or_default();
                    let res = a.get_string(fm, "TransferableGroupResourceName")?;
                    let file_path = a.get_string(fm, "FilePath")?.unwrap_or_default();
                    let file_stem = Path::new(&file_path)
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "Custom Item".into());
                    let selected = a.get_bool(opt, "IsSelected").unwrap_or(false);
                    out.push(PresetItem {
                        vm: opt,
                        id: format!("{norm_area}/{cat_short}/{tg_id}"),
                        area: norm_area.to_string(),
                        category: cat_short.clone(),
                        category_name: cat_name.clone(),
                        index_in_cat: idx_counter,
                        label: format!("Custom: {file_stem}"),
                        description: Some(format!("Closet custom item ({file_stem})")),
                        resource_name: res,
                        is_clear: false,
                        is_custom: true,
                        is_owned: true,
                        is_selected: selected,
                    });
                    idx_counter += 1;
                }
                "PresetOptionViewModel" => {
                    let pm = a.get_field_ptr(opt, "_model")?;
                    let tg_id = a
                        .get_string(opt, "TransferableGroupId")?
                        .unwrap_or_default();
                    let res = a
                        .get_field_ptr(pm, "resourceName")
                        .ok()
                        .and_then(|s| a.read_string(s))
                        .unwrap_or_default();
                    let code_segment = res
                        .split('/')
                        .rev()
                        .nth(1)
                        .unwrap_or(&tg_id)
                        .to_string();
                    let desc = vrm_protocol::preset_label(&res).map(|s| s.to_string());
                    let label = match &desc {
                        Some(d) => format!("{code_segment} — {d}"),
                        None => code_segment,
                    };
                    let owned = a.get_bool(opt, "IsOwned").unwrap_or(true);
                    let selected = a.get_bool(opt, "IsSelected").unwrap_or(false);
                    out.push(PresetItem {
                        vm: opt,
                        id: format!("{norm_area}/{cat_short}/{tg_id}"),
                        area: norm_area.to_string(),
                        category: cat_short.clone(),
                        category_name: cat_name.clone(),
                        index_in_cat: idx_counter,
                        label,
                        description: desc,
                        resource_name: Some(res),
                        is_clear: false,
                        is_custom: false,
                        is_owned: owned,
                        is_selected: selected,
                    });
                    idx_counter += 1;
                }
                _ => {}
            }
        }
    }
    Ok(out)
}

pub fn list_presets(params: &Value) -> Result<Value> {
    let area = params
        .get("area")
        .and_then(|v| v.as_str())
        .unwrap_or("face")
        .to_string();
    let category_filter = params
        .get("category")
        .and_then(|v| v.as_str())
        .map(|s| s.to_ascii_lowercase());
    let search_filter = params
        .get("search")
        .and_then(|v| v.as_str())
        .map(|s| s.to_ascii_lowercase());
    let owned_only = params
        .get("owned_only")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let include_custom = params
        .get("include_custom")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let offset = params.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let limit = params
        .get("limit")
        .and_then(|v| v.as_u64())
        .unwrap_or(100)
        .clamp(1, 500) as usize;
    let expected = check_expected_token(params).map(|s| s.to_string());

    crate::run_on_main_thread(|a| {
        let m = resolve_live_model(a, expected.as_deref())?;
        let all = collect_presets_in_area(a, &m, &area, include_custom)?;

        let mut cat_counts: BTreeMap<String, (String, usize)> = BTreeMap::new();
        for p in &all {
            let entry = cat_counts
                .entry(p.category.clone())
                .or_insert_with(|| (p.category_name.clone(), 0));
            entry.1 += 1;
        }

        let filtered: Vec<&PresetItem> = all
            .iter()
            .filter(|p| {
                if owned_only && !p.is_owned {
                    return false;
                }
                if let Some(ref cf) = category_filter {
                    if p.category.to_ascii_lowercase() != *cf
                        && !p.category_name.to_ascii_lowercase().contains(cf)
                    {
                        return false;
                    }
                }
                if let Some(ref sf) = search_filter {
                    let hay = format!(
                        "{} {} {} {}",
                        p.id,
                        p.category,
                        p.category_name,
                        p.label
                    )
                    .to_ascii_lowercase();
                    if !hay.contains(sf) {
                        return false;
                    }
                }
                true
            })
            .collect();

        let total = filtered.len();
        let page: Vec<Value> = filtered
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|p| {
                let mut j = json!({
                    "id": p.id,
                    "category": p.category,
                    "category_name": p.category_name,
                    "index": p.index_in_cat,
                    "label": p.label,
                    "selected": p.is_selected,
                });
                if let Some(ref d) = p.description {
                    j["description"] = json!(d);
                }
                if p.is_clear {
                    j["clear"] = json!(true);
                }
                if p.is_custom {
                    j["custom"] = json!(true);
                }
                j
            })
            .collect();

        let available_cat_names: Vec<String> = cat_counts.keys().cloned().collect();
        let categories: Vec<Value> = cat_counts
            .into_iter()
            .map(|(id, (name, count))| json!({ "category": id, "name": name, "count": count }))
            .collect();

        let mut out = json!({
            "model_token": m.token,
            "area": area,
            "categories": categories,
            "total": total,
            "offset": offset,
            "next_offset": if offset + limit < total { Some(offset + limit) } else { None },
            "presets": page,
        });
        if total == 0 {
            if let Some(ref cf) = category_filter {
                let extra = if area.eq_ignore_ascii_case("face")
                    && (cf == "eyeiris" || cf == "iris")
                {
                    " (Tip: for iris presets in area 'face', use category 'Eye'; for iris colors/textures, use 'Iris'.)"
                } else {
                    ""
                };
                out["hint"] = json!(format!(
                    "No presets matched category '{cf}' in area '{area}'. Available categories: [{}]{extra}",
                    available_cat_names.join(", ")
                ));
            }
        }
        Ok(out)
    })
}

pub fn apply_preset(params: &Value) -> Result<Value> {
    let expected = check_expected_token(params).map(|s| s.to_string());
    let preset_id = params
        .get("preset_id")
        .or_else(|| params.get("id"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let area_param = params.get("area").and_then(|v| v.as_str());
    let cat_param = params.get("category").and_then(|v| v.as_str());
    let index_param = params.get("index").and_then(|v| v.as_u64()).map(|n| n as usize);

    let area = if let Some(a_str) = area_param {
        a_str.to_string()
    } else if let Some(ref pid) = preset_id {
        pid.split('/')
            .next()
            .ok_or_else(|| anyhow!("Invalid preset_id '{pid}'"))?
            .to_string()
    } else {
        bail!("Provide 'preset_id' (e.g. 'face/EyeSet/...') or ('area', 'category', 'index')");
    };
    let clear_keyword = preset_id
        .as_deref()
        .map(|s| is_clear_preset_keyword(s.rsplit('/').next().unwrap_or(s)))
        .unwrap_or(false);
    let category_hint = preset_id.as_deref().and_then(preset_category_hint);

    let applied_info = crate::run_on_main_thread(|a| {
        let m = resolve_live_model(a, expected.as_deref())?;
        ensure_edit_screen(a, &m)?;
        let items = collect_presets_in_area(a, &m, &area, true)?;

        let target = if let Some(ref pid) = preset_id {
            items
                .iter()
                .find(|p| p.id.eq_ignore_ascii_case(pid))
                .ok_or_else(|| {
                    let has_builtin_clear = category_hint.map(|cat| {
                        items.iter().any(|p| {
                            p.is_clear
                                && (p.category.eq_ignore_ascii_case(cat)
                                    || p.category_name.eq_ignore_ascii_case(cat))
                        })
                    }).unwrap_or(false);
                    if clear_keyword && !has_builtin_clear {
                        let category = category_hint.unwrap_or_else(|| cat_param.unwrap_or("unknown"));
                        anyhow!(
                            "NO_BUILTIN_CLEAR_PRESET: category '{area}/{category}' has no built-in clear/none preset in VRoid Studio; use explicit transparent-texture replacement via unlock-textures + import-texture"
                        )
                    } else {
                        anyhow!("UNKNOWN_PRESET: '{pid}'")
                    }
                })?
        } else if let (Some(cat), Some(idx)) = (cat_param, index_param) {
            items
                .iter()
                .find(|p| {
                    (p.category.eq_ignore_ascii_case(cat)
                        || p.category_name.eq_ignore_ascii_case(cat))
                        && p.index_in_cat == idx
                })
                .ok_or_else(|| anyhow!("UNKNOWN_PRESET at {area}/{cat}[{idx}]"))?
        } else {
            bail!("Provide 'preset_id' or ('area', 'category', 'index')");
        };

        if !target.is_owned {
            bail!("PRESET_NOT_OWNED: '{}'", target.id);
        }

        if target.is_clear {
            a.invoke(target.vm, "ClearTransferableGroup", &[])?;
        } else {
            a.set_bool(target.vm, "IsSelected", true)?;
        }

        Ok((
            target.id.clone(),
            target.category.clone(),
            target.label.clone(),
            target.is_clear,
            m.token,
        ))
    })?;

    wait_until_settled(4, Duration::from_secs(40))?;
    Ok(json!({
        "ok": true,
        "preset_id": applied_info.0,
        "category": applied_info.1,
        "label": applied_info.2,
        "cleared": applied_info.3,
        "model_token": applied_info.4,
    }))
}

pub fn list_parts() -> Result<Value> {
    crate::run_on_main_thread(|a| {
        let m = resolve_live_model(a, None)?;
        let active_model = a.get_obj(m.context, "ActiveModel")?;
        let groups_dict = a.invoke(active_model, "GetActiveTransferableGroups", &[])?;
        let values = a.get_obj(groups_dict, "Values")?;
        let mut parts = Vec::new();
        for g in a.enumerate(values)? {
            if g.is_null() {
                continue;
            }
            let id = a.get_string(g, "Id")?.unwrap_or_default();
            let gtype = a.get_string(g, "Type")?.unwrap_or_default();
            let res = a.get_string(g, "ResourceName")?.unwrap_or_default();
            let orig_res = a.get_string(g, "OriginalResourceName")?;
            let custom = res.starts_with("user/");
            let updated = a.get_bool(g, "UpdatedSinceLastRevision").unwrap_or(false);
            let desc = vrm_protocol::preset_label(&res);
            parts.push(json!({
                "id": id,
                "slot": gtype.rsplit('.').next().unwrap_or(&gtype),
                "group_type": gtype,
                "resource_name": res,
                "original_resource_name": orig_res,
                "description": desc,
                "custom": custom,
                "modified": updated,
            }));
        }
        Ok(json!({
            "model_token": m.token,
            "count": parts.len(),
            "parts": parts,
        }))
    })
}

fn create_noop_and_log_delegates(
    a: &Il2CppApi,
) -> Result<(*mut Il2CppObject, *mut Il2CppObject)> {
    let type_cls = a.find_class("mscorlib", "System.Type")?;
    let del_cls = a.find_class("mscorlib", "System.Delegate")?;
    let create_del = a.find_method_by_param_types(
        del_cls,
        "CreateDelegate",
        &["System.Type", "System.Reflection.MethodInfo"],
    )?;

    let thread_cls = a.find_class("mscorlib", "System.Threading.Thread")?;
    let thread_ty = a.system_type(thread_cls)?;
    let get_method = a.find_method_by_param_types(
        unsafe { (a.object_get_class)(thread_ty) },
        "GetMethod",
        &["System.String", "System.Type[]"],
    )?;
    let empty_types = unsafe { (a.array_new)(type_cls, 0) };
    let mb_name = a.new_string("MemoryBarrier");
    let noop_mi = a.invoke_raw(
        get_method,
        thread_ty as *mut c_void,
        &[mb_name as *mut c_void, empty_types as *mut c_void],
    )?;
    let action_cls = a.find_class("mscorlib", "System.Action")?;
    let action_ty = a.system_type(action_cls)?;
    let ok_del = a.invoke_raw(
        create_del,
        ptr::null_mut(),
        &[action_ty as *mut c_void, noop_mi as *mut c_void],
    )?;

    // Parameter #2 of LoadAndReplaceTransferableGroup is Action<Exception>
    let ctx_cls = a.find_class("VRoidCore", "VRoidCore.Editing.Context")?;
    let load_m = a.find_method(ctx_cls, "LoadAndReplaceTransferableGroup", 4)?;
    let action_exc_pty = unsafe { (a.method_get_param)(load_m, 2) };
    let action_exc_cls = unsafe { (a.class_from_il2cpp_type)(action_exc_pty) };
    let action_exc_ty = a.system_type(action_exc_cls)?;

    let debug_cls = a.find_class("UnityEngine.CoreModule", "UnityEngine.Debug")?;
    let debug_ty = a.system_type(debug_cls)?;
    let exc_cls = a.find_class("mscorlib", "System.Exception")?;
    let exc_ty = a.system_type(exc_cls)?;
    let one_type = unsafe { (a.array_new)(type_cls, 1) };
    unsafe {
        let hdr = (a.array_object_header_size)() as usize;
        let slot = (one_type as *mut u8).add(hdr) as *mut *mut Il2CppObject;
        *slot = exc_ty;
    }
    let log_name = a.new_string("LogException");
    let log_mi = a.invoke_raw(
        get_method,
        debug_ty as *mut c_void,
        &[log_name as *mut c_void, one_type as *mut c_void],
    )?;
    let fail_del = a.invoke_raw(
        create_del,
        ptr::null_mut(),
        &[action_exc_ty as *mut c_void, log_mi as *mut c_void],
    )?;
    Ok((ok_del, fail_del))
}

pub fn replace_part(params: &Value) -> Result<Value> {
    let expected = check_expected_token(params).map(|s| s.to_string());
    let part_id = params
        .get("part_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("Missing 'part_id' (*.transferablegroup)"))?
        .to_string();
    let preserve_material = params
        .get("preserve_material")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let token = crate::run_on_main_thread(|a| {
        let m = resolve_live_model(a, expected.as_deref())?;
        ensure_edit_screen(a, &m)?;
        let registry = a.get_field_ptr(m.main_model, "customItemRegistry")?;
        let catalog = a.get_field_ptr(registry, "_assetCatalog")?;
        let s_id = a.new_string(&part_id);
        let exists_box = a.invoke(catalog, "ContainsId", &[s_id as *mut c_void])?;
        if a.unbox::<u8>(exists_box)? == 0 {
            bail!("UNKNOWN_PART_ID: '{part_id}' is not in VRoid's asset catalog");
        }
        let (ok_del, fail_del) = create_noop_and_log_delegates(a)?;
        let mut keep_mat: u8 = if preserve_material { 1 } else { 0 };
        a.invoke(
            m.context,
            "LoadAndReplaceTransferableGroup",
            &[
                s_id as *mut c_void,
                ok_del as *mut c_void,
                fail_del as *mut c_void,
                &mut keep_mat as *mut u8 as *mut c_void,
            ],
        )?;
        Ok(m.token)
    })?;

    wait_until_settled(4, Duration::from_secs(30))?;
    Ok(json!({
        "ok": true,
        "part_id": part_id,
        "model_token": token,
    }))
}

pub fn save_custom_items(params: &Value) -> Result<Value> {
    let expected = check_expected_token(params).map(|s| s.to_string());
    let filter_types: Option<Vec<String>> = params.get("types").and_then(|v| v.as_array()).map(|arr| {
        arr.iter()
            .filter_map(|x| x.as_str().map(|s| s.to_ascii_lowercase()))
            .collect()
    });

    crate::run_on_main_thread(|a| {
        let m = resolve_live_model(a, expected.as_deref())?;
        ensure_edit_screen(a, &m)?;
        let mut saved = Vec::new();
        for area in ["face", "body", "hair", "clothing"] {
            let selector = selector_for_area(a, m.edit_root, area)?;
            for cat in walk_categories(a, selector)? {
                if let Ok(temp_vm) = a.get_field_ptr(cat, "_temporaryCustomItemViewModel") {
                    if temp_vm.is_null() {
                        continue;
                    }
                    let savable = a
                        .get_field_val::<u8>(temp_vm, "_wearingCustomItemSavableTransferableGroup")
                        .unwrap_or(0)
                        != 0;
                    if !savable {
                        continue;
                    }
                    let tkey = a.get_string(cat, "TranslationKey")?.unwrap_or_default();
                    let slot = tkey.rsplit('.').next().unwrap_or(&tkey).to_string();
                    if let Some(ref ft) = filter_types {
                        if !ft.contains(&slot.to_ascii_lowercase()) {
                            continue;
                        }
                    }
                    let mut try_overwrite: u8 = 0;
                    a.invoke(
                        temp_vm,
                        "SaveAsCustomItem",
                        &[&mut try_overwrite as *mut u8 as *mut c_void],
                    )?;
                    saved.push(slot);
                }
            }
        }
        Ok(json!({
            "ok": true,
            "saved_slots": saved,
            "model_token": m.token,
        }))
    })
}

pub fn import_custom_item(params: &Value) -> Result<Value> {
    let path_str = params
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("Missing 'path' to .vroidcustomitem"))?;
    let p = Path::new(path_str);
    if !p.is_file() {
        bail!("FILE_NOT_FOUND: '{}'", p.display());
    }
    let abs_path = std::fs::canonicalize(p)
        .unwrap_or_else(|_| p.to_path_buf())
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .to_string();

    let expected = check_expected_token(params).map(|s| s.to_string());

    let task = crate::run_on_main_thread(|a| {
        let m = resolve_live_model(a, expected.as_deref())?;
        ensure_edit_screen(a, &m)?;
        let s_path = a.new_string(&abs_path);
        let t = a.invoke(
            m.edit_root,
            "ImportCustomItem",
            &[s_path as *mut c_void],
        );
        if let Ok(task_obj) = t {
            if !task_obj.is_null() && a.has_method(task_obj, "get_IsCompleted", 0) {
                return Ok(Some(GcHandle::new(task_obj)?));
            }
            return Ok(None);
        }
        // Fallback through CustomItemRegistry.LoadCustomItemContentFromPath
        let registry = a.get_field_ptr(m.main_model, "customItemRegistry")?;
        let load_task = a.invoke(
            registry,
            "LoadCustomItemContentFromPath",
            &[s_path as *mut c_void],
        )?;
        Ok(Some(GcHandle::new(load_task)?))
    })?;

    if let Some(th) = task {
        wait_for_task(th, Duration::from_secs(45))?;
    }
    wait_until_settled(3, Duration::from_secs(30))?;

    // Dismiss any "Imported successfully" modal dialog automatically if shown
    let _ = crate::run_on_main_thread(|a| {
        let (_, main_vm) = crate::ops::state::find_main_vm(a)?;
        let dlg_vm = a.get_obj(main_vm, "DialogProviderViewModel")?;
        if !dlg_vm.is_null() && a.has_method(dlg_vm, "Dismiss", 0) {
            let _ = a.invoke(dlg_vm, "Dismiss", &[]);
        }
        Ok(())
    });

    Ok(json!({
        "ok": true,
        "imported_path": abs_path,
    }))
}

fn resolve_get_object_tex2d_mi(
    a: &Il2CppApi,
    fs_obj: *mut Il2CppObject,
) -> Result<*mut Il2CppObject> {
    if let Ok(guard) = GET_OBJ_TEX2D_MI.lock() {
        if let Some(ref h) = *guard {
            let p = h.target();
            if !p.is_null() {
                return Ok(p);
            }
        }
    }

    let fs_cls = unsafe { (a.object_get_class)(fs_obj) };
    let fs_ty = a.system_type(fs_cls)?;
    let fs_ty_cls = unsafe { (a.object_get_class)(fs_ty) };
    let get_methods_base = a.find_method(fs_ty_cls, "GetMethods", 0)?;
    let get_methods = unsafe {
        let vm = (a.object_get_virtual_method)(fs_ty, get_methods_base);
        if vm.is_null() {
            get_methods_base
        } else {
            vm
        }
    };
    let methods_arr = a.invoke_raw(get_methods, fs_ty as *mut c_void, &[])?;
    let mut open_mi: *mut Il2CppObject = ptr::null_mut();
    for mi in a.read_ref_array(methods_arr) {
        if mi.is_null() {
            continue;
        }
        let name = a.get_string(mi, "Name").ok().flatten().unwrap_or_default();
        if name != "GetObject" {
            continue;
        }
        let is_gen = a.get_bool(mi, "IsGenericMethodDefinition").unwrap_or(false);
        if !is_gen {
            continue;
        }
        let mi_cls = unsafe { (a.object_get_class)(mi) };
        if let Ok(gp_base) = a.find_method(mi_cls, "GetParameters", 0) {
            let gp = unsafe {
                let vm = (a.object_get_virtual_method)(mi, gp_base);
                if vm.is_null() { gp_base } else { vm }
            };
            if let Ok(parr) = a.invoke_raw(gp, mi as *mut c_void, &[]) {
                if a.read_ref_array(parr).len() == 1 {
                    open_mi = mi;
                    break;
                }
            }
        }
    }
    if open_mi.is_null() {
        bail!("ResourcesFileSystem.GetObject<T>(string) generic method not found");
    }

    let type_cls = a.find_class("mscorlib", "System.Type")?;
    let tex_cls = a.find_class("UnityEngine.CoreModule", "UnityEngine.Texture2D")?;
    let tex_ty = a.system_type(tex_cls)?;
    let one_type = unsafe { (a.array_new)(type_cls, 1) };
    unsafe {
        let hdr = (a.array_object_header_size)() as usize;
        let slot = (one_type as *mut u8).add(hdr) as *mut *mut Il2CppObject;
        *slot = tex_ty;
    }

    let mi_cls = unsafe { (a.object_get_class)(open_mi) };
    let make_gen_base = a.find_method_by_param_types(
        mi_cls,
        "MakeGenericMethod",
        &["System.Type[]"],
    )?;
    let make_gen = unsafe {
        let vm = (a.object_get_virtual_method)(open_mi, make_gen_base);
        if vm.is_null() { make_gen_base } else { vm }
    };
    let closed_mi = a.invoke_raw(
        make_gen,
        open_mi as *mut c_void,
        &[one_type as *mut c_void],
    )?;
    if closed_mi.is_null() {
        bail!("MakeGenericMethod(Texture2D) returned null");
    }

    if let Ok(mut guard) = GET_OBJ_TEX2D_MI.lock() {
        if let Ok(h) = GcHandle::new(closed_mi) {
            *guard = Some(h);
        }
    }
    Ok(closed_mi)
}

fn fetch_preset_thumbnail_png(
    a: &Il2CppApi,
    m: &LiveModel,
    item: &PresetItem,
) -> Option<Vec<u8>> {
    if item.is_clear {
        return None;
    }
    if item.is_custom {
        if let Ok(enc) = a.invoke(item.vm, "GetEncodedThumbnail", &[]) {
            if !enc.is_null() {
                let cls = unsafe { (a.object_get_class)(enc) };
                if unsafe { (a.class_get_rank)(cls) } > 0 {
                    if let Ok(bytes) = a.read_byte_array(enc) {
                        if !bytes.is_empty() {
                            return Some(bytes);
                        }
                    }
                } else if a.try_find_field(cls, "array").is_some() {
                    if let Ok(inner) = a.get_field_ptr(enc, "array") {
                        if let Ok(bytes) = a.read_byte_array(inner) {
                            if !bytes.is_empty() {
                                return Some(bytes);
                            }
                        }
                    }
                }
            }
        }
        return None;
    }

    let res_name = item.resource_name.as_deref()?;
    let cut = res_name.find("/TransferableGroupType.")?;
    let slug = res_name[..cut].to_ascii_lowercase().replace('/', "-");
    let bundle = format!("vroid-thumbnails-{slug}");
    let asset_path = format!("Assets/vroid-vroidcoredata/AssetBundles/Thumbnails/{bundle}/thumbnail.png");

    let asset_storage = a.get_field_ptr(m.main_model, "assetStorage").ok()?;
    if asset_storage.is_null() {
        return None;
    }
    let bundle_mgr = a.get_field_ptr(asset_storage, "bundleManager").ok()?;
    if bundle_mgr.is_null() {
        return None;
    }
    let s_bundle = a.new_string(&bundle);
    let fs_obj = a
        .invoke(bundle_mgr, "OpenReadOnly", &[s_bundle as *mut c_void])
        .ok()?;
    if fs_obj.is_null() {
        return None;
    }

    let closed_mi = resolve_get_object_tex2d_mi(a, fs_obj).ok()?;
    let obj_cls = a.find_class("mscorlib", "System.Object").ok()?;
    let one_arg = unsafe { (a.array_new)(obj_cls, 1) };
    let s_path = a.new_string(&asset_path);
    unsafe {
        let hdr = (a.array_object_header_size)() as usize;
        let slot = (one_arg as *mut u8).add(hdr) as *mut *mut Il2CppObject;
        *slot = s_path as *mut Il2CppObject;
    }

    let closed_cls = unsafe { (a.object_get_class)(closed_mi) };
    let invoke_m = a
        .find_method_by_param_types(
            closed_cls,
            "Invoke",
            &["System.Object", "System.Object[]"],
        )
        .ok()?;
    let tex_obj = a
        .invoke_raw(
            invoke_m,
            closed_mi as *mut c_void,
            &[fs_obj as *mut c_void, one_arg as *mut c_void],
        )
        .ok()?;
    if tex_obj.is_null() {
        return None;
    }

    let img_conv_cls = a
        .find_class(
            "UnityEngine.ImageConversionModule",
            "UnityEngine.ImageConversion",
        )
        .ok()?;
    let png_arr = a
        .invoke_static(img_conv_cls, "EncodeToPNG", &[tex_obj as *mut c_void])
        .ok()?;
    a.read_byte_array(png_arr).ok().filter(|b| !b.is_empty())
}

pub fn preset_thumbnails(params: &Value) -> Result<Value> {
    let area = params
        .get("area")
        .and_then(|v| v.as_str())
        .unwrap_or("face")
        .to_string();
    let category_filter = params
        .get("category")
        .and_then(|v| v.as_str())
        .map(|s| s.to_ascii_lowercase());
    let search_filter = params
        .get("search")
        .and_then(|v| v.as_str())
        .map(|s| s.to_ascii_lowercase());
    let indices_filter: Option<Vec<usize>> = params
        .get("indices")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_u64().map(|n| n as usize))
                .collect()
        });
    let include_custom = params
        .get("include_custom")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let offset = params.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let limit = params
        .get("limit")
        .and_then(|v| v.as_u64())
        .unwrap_or(20)
        .clamp(1, 36) as usize;
    let expected = check_expected_token(params).map(|s| s.to_string());

    crate::run_on_main_thread(|a| {
        let m = resolve_live_model(a, expected.as_deref())?;
        let all = collect_presets_in_area(a, &m, &area, include_custom)?;

        let mut cat_counts: BTreeMap<String, (String, usize)> = BTreeMap::new();
        for p in &all {
            if !p.is_clear && p.is_owned {
                let entry = cat_counts
                    .entry(p.category.clone())
                    .or_insert_with(|| (p.category_name.clone(), 0));
                entry.1 += 1;
            }
        }
        let categories: Vec<Value> = cat_counts
            .into_iter()
            .map(|(id, (name, count))| json!({ "category": id, "name": name, "count": count }))
            .collect();

        let filtered: Vec<&PresetItem> = all
            .iter()
            .filter(|p| {
                if p.is_clear || !p.is_owned {
                    return false;
                }
                if let Some(ref cf) = category_filter {
                    if p.category.to_ascii_lowercase() != *cf
                        && !p.category_name.to_ascii_lowercase().contains(cf)
                    {
                        return false;
                    }
                }
                if let Some(ref idx_list) = indices_filter {
                    if !idx_list.contains(&p.index_in_cat) {
                        return false;
                    }
                }
                if let Some(ref sf) = search_filter {
                    let hay = format!(
                        "{} {} {} {}",
                        p.id, p.category, p.category_name, p.label
                    )
                    .to_ascii_lowercase();
                    if !hay.contains(sf) {
                        return false;
                    }
                }
                true
            })
            .collect();

        let total = filtered.len();
        let mut items_out = Vec::new();
        for p in filtered.into_iter().skip(offset).take(limit) {
            let png_opt = fetch_preset_thumbnail_png(a, &m, p);
            items_out.push(json!({
                "id": p.id,
                "category": p.category,
                "index": p.index_in_cat,
                "label": p.label,
                "description": p.description,
                "selected": p.is_selected,
                "has_thumbnail": png_opt.is_some(),
                "png_base64": png_opt.map(|b| base64::engine::general_purpose::STANDARD.encode(b)),
            }));
        }

        Ok(json!({
            "model_token": m.token,
            "area": area,
            "categories": categories,
            "total": total,
            "offset": offset,
            "next_offset": if offset + limit < total { Some(offset + limit) } else { None },
            "count": items_out.len(),
            "presets": items_out,
        }))
    })
}
