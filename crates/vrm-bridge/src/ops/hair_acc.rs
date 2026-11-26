use crate::il2cpp::{ColorRgba, GcHandle, Il2CppApi, Il2CppObject, Quat, Vec3};
use crate::ops::state::{
    check_expected_token, ensure_edit_screen, resolve_live_model, selector_for_area,
    wait_until_settled, walk_categories, LiveModel,
};
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::ffi::c_void;
use std::ptr;
use std::sync::Mutex;
use std::time::Duration;

static DESIGN_EDITOR_HOLD: Mutex<Option<(String, GcHandle)>> = Mutex::new(None);
static BONE_EDITOR_HOLD: Mutex<Option<(String, GcHandle)>> = Mutex::new(None);

pub(crate) const VALID_HAIR_CATS: &[&str] = &[
    "HairFront",
    "HairBack",
    "AllHair",
    "HairTied",
    "HairSideburns",
    "HairAhoge",
    "HairHanege",
];

pub(crate) fn normalize_hair_cat(raw: &str) -> Result<&'static str> {
    for &c in VALID_HAIR_CATS {
        if c.eq_ignore_ascii_case(raw) {
            return Ok(c);
        }
    }
    match raw.to_ascii_lowercase().as_str() {
        "front" | "bangs" => Ok("HairFront"),
        "back" => Ok("HairBack"),
        "overall" | "all" => Ok("AllHair"),
        "extensions" | "tied" => Ok("HairTied"),
        "side" | "sideburns" => Ok("HairSideburns"),
        "ahoge" => Ok("HairAhoge"),
        "extra" | "hanege" => Ok("HairHanege"),
        _ => bail!(
            "INVALID_HAIR_CATEGORY '{raw}' (expected one of {:?})",
            VALID_HAIR_CATS
        ),
    }
}

pub(crate) fn ensure_hair_design_editor(
    a: &Il2CppApi,
    m: &LiveModel,
    category: &str,
) -> Result<*mut Il2CppObject> {
    let cat_key = normalize_hair_cat(category)?;
    let selector = selector_for_area(a, m.edit_root, "hair")?;
    let cat_vm = walk_categories(a, selector)?
        .into_iter()
        .find(|&c| {
            a.get_string(c, "TranslationKey")
                .ok()
                .flatten()
                .map(|k| k.rsplit('.').next() == Some(cat_key))
                .unwrap_or(false)
        })
        .ok_or_else(|| anyhow!("Hair category '{cat_key}' not found"))?;
    a.invoke(selector, "set_SelectedCategory", &[cat_vm as *mut c_void])?;

    let hair_ed = a.get_obj(m.edit_root, "HairEditor")?;
    let hair_model = a.get_obj(hair_ed, "Model")?;
    let cat_model = a.get_field_ptr(cat_vm, "_categoryModel")?;
    let ttypes = a.enumerate(a.get_field_ptr(cat_model, "transferableTypes")?)?;
    if let Some(&first_ty) = ttypes.first() {
        a.invoke(
            hair_model,
            "SetTransferableType",
            &[first_ty as *mut c_void],
        )?;
    }

    let mut design = a.get_obj(hair_ed, "DesignEditor")?;
    if design.is_null() {
        let mut hold = DESIGN_EDITOR_HOLD
            .lock()
            .map_err(|_| anyhow!("DESIGN_EDITOR_HOLD poisoned"))?;
        if let Some((tok, h)) = hold.as_ref() {
            if tok == &m.token && !h.target().is_null() {
                design = h.target();
            }
        }
        if design.is_null() {
            let de_cls = a.find_class(
                "VRoid.Studio",
                "VRoid.Studio.HairEditor.DesignEditor.ViewModel",
            )?;
            design = a.alloc_object(de_cls)?;
            let resources = a.get_obj(m.edit_root, "Resources")?;
            let cur_file_vm = a.get_obj(m.main_vm, "CurrentFile")?;
            let engine_vm = a.get_obj(cur_file_vm, "Engine")?;
            let action_handler = a.get_obj(m.main_vm, "ActionHandler")?;
            a.invoke(
                design,
                ".ctor",
                &[
                    resources as *mut c_void,
                    cur_file_vm as *mut c_void,
                    m.global_bus as *mut c_void,
                    hair_model as *mut c_void,
                    m.engine as *mut c_void,
                    engine_vm as *mut c_void,
                    hair_ed as *mut c_void,
                    action_handler as *mut c_void,
                ],
            )?;
            *hold = Some((m.token.clone(), GcHandle::new(design)?));
        }
        a.invoke(hair_ed, "set_DesignEditor", &[design as *mut c_void])?;
    }
    a.invoke(design, "UpdateLists", &[])?;
    Ok(design)
}

fn ensure_hair_bone_editor(
    a: &Il2CppApi,
    m: &LiveModel,
    category: &str,
) -> Result<*mut Il2CppObject> {
    let _ = ensure_hair_design_editor(a, m, category)?;
    let hair_ed = a.get_obj(m.edit_root, "HairEditor")?;
    let mut bone = a.get_obj(hair_ed, "BoneEditor")?;
    if bone.is_null() {
        let mut hold = BONE_EDITOR_HOLD
            .lock()
            .map_err(|_| anyhow!("BONE_EDITOR_HOLD poisoned"))?;
        if let Some((tok, h)) = hold.as_ref() {
            if tok == &m.token && !h.target().is_null() {
                bone = h.target();
            }
        }
        if bone.is_null() {
            let be_cls = a.find_class(
                "VRoid.Studio",
                "VRoid.Studio.HairEditor.BoneEditor.ViewModel",
            )?;
            bone = a.alloc_object(be_cls)?;
            let resources = a.get_obj(m.edit_root, "Resources")?;
            let cur_file_vm = a.get_obj(m.main_vm, "CurrentFile")?;
            let hair_model = a.get_obj(hair_ed, "Model")?;
            let saving_model = a.get_obj(hair_ed, "MultiCustomItemSavingModelNonBaseHair")?;
            a.invoke(
                bone,
                ".ctor",
                &[
                    resources as *mut c_void,
                    cur_file_vm as *mut c_void,
                    m.global_bus as *mut c_void,
                    hair_model as *mut c_void,
                    hair_ed as *mut c_void,
                    saving_model as *mut c_void,
                ],
            )?;
            *hold = Some((m.token.clone(), GcHandle::new(bone)?));
        }
        a.invoke(hair_ed, "set_BoneEditor", &[bone as *mut c_void])?;
    }
    a.invoke(bone, "UpdateLists", &[])?;
    Ok(bone)
}

pub fn clear_hair_guides(a: &Il2CppApi, m: &LiveModel) {
    if let Ok(hair_ed) = a.get_obj(m.edit_root, "HairEditor") {
        if !hair_ed.is_null() {
            if let Ok(bone) = a.get_obj(hair_ed, "BoneEditor") {
                if !bone.is_null() {
                    let _ = a.invoke(bone, "ClearSelection", &[]);
                    let _ = a.invoke(bone, "OnLeaveFeature", &[]);
                }
            }
            if let Ok(design) = a.get_obj(hair_ed, "DesignEditor") {
                if !design.is_null() {
                    let _ = a.invoke(design, "set_SelectedItem", &[ptr::null_mut()]);
                    let _ = a.invoke(design, "ClearSelectHairOutLine", &[]);
                }
            }
        }
    }
}

fn hair_node_id(a: &Il2CppApi, node: *mut Il2CppObject) -> Result<String> {
    let path = if a.has_method(node, "get_HairStrandPath", 0) {
        a.get_obj(node, "HairStrandPath")?
    } else {
        a.get_obj(node, "HairGroupPath")?
    };
    let mut segs = Vec::new();
    for k in ["TransferableId", "HairGroupId", "HairStrandId"] {
        if a.has_method(path, &format!("get_{k}"), 0) {
            if let Some(s) = a.get_string(path, k)? {
                segs.push(s);
            }
        }
    }
    Ok(segs.join("/"))
}

pub(crate) fn collect_hair_nodes(
    a: &Il2CppApi,
    design: *mut Il2CppObject,
) -> Result<Vec<(*mut Il2CppObject, String, Option<String>)>> {
    let mut out = Vec::new();
    fn walk(
        a: &Il2CppApi,
        n: *mut Il2CppObject,
        parent: Option<String>,
        out: &mut Vec<(*mut Il2CppObject, String, Option<String>)>,
    ) -> Result<()> {
        if n.is_null() {
            return Ok(());
        }
        let id = hair_node_id(a, n)?;
        out.push((n, id.clone(), parent));
        if a.has_method(n, "get_Children", 0) {
            for c in a.enumerate(a.get_obj(n, "Children")?)? {
                walk(a, c, Some(id.clone()), out)?;
            }
        }
        Ok(())
    }
    for g in a.enumerate(a.get_obj(design, "HairGroups")?)? {
        walk(a, g, None, &mut out)?;
    }
    Ok(out)
}

pub(crate) fn find_material_param_vm(
    a: &Il2CppApi,
    design: *mut Il2CppObject,
    node_obj: *mut Il2CppObject,
) -> Option<*mut Il2CppObject> {
    let mode = a.get_obj(design, "Mode").ok()?;
    if mode.is_null() {
        return None;
    }
    let prop = a.invoke(mode, "CreateProperty", &[node_obj as *mut c_void]).ok()?;
    if prop.is_null() {
        return None;
    }
    let groups = a.enumerate(a.get_obj(prop, "Groups").ok()?).ok()?;
    for g in groups {
        let items = a.enumerate(a.get_obj(g, "ParameterItems").ok()?).ok()?;
        for p in items {
            if !p.is_null() && a.has_method(p, "CreateNewSharedHairMaterial", 0) {
                return Some(p);
            }
        }
    }
    None
}

pub(crate) fn selected_shared_hair_material_id(
    a: &Il2CppApi,
    mat_param_vm: *mut Il2CppObject,
) -> Option<String> {
    if mat_param_vm.is_null() {
        return None;
    }
    let sel = a.get_obj(mat_param_vm, "SelectedMaterial").ok()?;
    if sel.is_null() {
        return None;
    }
    let mpath = a.get_obj(sel, "MaterialPath").ok()?;
    if mpath.is_null() {
        return None;
    }
    a.get_string(mpath, "SharedHairMaterialId")
        .ok()
        .flatten()
        .filter(|s| !s.is_empty())
}

pub fn list_hair_groups(params: &Value) -> Result<Value> {
    let category = params
        .get("category")
        .and_then(|v| v.as_str())
        .unwrap_or("HairFront");
    let detail_node = params.get("node_id").and_then(|v| v.as_str());
    let expected = check_expected_token(params).map(|s| s.to_string());

    crate::run_on_main_thread(|a| {
        let m = resolve_live_model(a, expected.as_deref())?;
        let design = ensure_hair_design_editor(a, &m, category)?;
        let nodes = collect_hair_nodes(a, design)?;
        let mut list = Vec::new();

        for (n, id, parent) in &nodes {
            let name = a.display_label(*n, id);
            let visible = a.get_bool(*n, "IsVisible").unwrap_or(true);
            let kind = a.obj_class_name(*n);
            let mut item = json!({
                "id": id,
                "parent": parent,
                "name": name,
                "kind": kind,
                "visible": visible,
            });
            if parent.is_none() {
                if let Some(mp_vm) = find_material_param_vm(a, design, *n) {
                    item["material_id"] = json!(selected_shared_hair_material_id(a, mp_vm));
                }
            }
            if detail_node.map(|dn| dn == id).unwrap_or(false) {
                let mode = a.get_obj(design, "Mode")?;
                let prop = a.invoke(mode, "CreateProperty", &[*n as *mut c_void])?;
                let mut sub_params = Vec::new();
                for (gi, g) in a.enumerate(a.get_obj(prop, "Groups")?)?.into_iter().enumerate() {
                    let g_header = a.get_string(g, "TranslatedHeader")?.unwrap_or_default();
                    for (pi, p) in a
                        .enumerate(a.get_obj(g, "ParameterItems")?)?
                        .into_iter()
                        .enumerate()
                    {
                        let p_label = a.display_label(p, &format!("{gi}/{pi}"));
                        if a.has_method(p, "get_MinValue", 0) && a.has_method(p, "set_Value", 1) {
                            let val_m =
                                a.find_method(unsafe { (a.object_get_class)(p) }, "get_Value", 0)?;
                            let ret_ty = a.type_name_of(unsafe { (a.method_get_return_type)(val_m) });
                            if ret_ty == "System.Int32" {
                                sub_params.push(json!({
                                    "key": format!("{gi}/{pi}"),
                                    "group": g_header,
                                    "label": p_label,
                                    "type": "int",
                                    "value": a.get_i32(p, "Value")?,
                                    "min": a.get_i32(p, "MinValue")?,
                                    "max": a.get_i32(p, "MaxValue")?,
                                }));
                            } else {
                                sub_params.push(json!({
                                    "key": format!("{gi}/{pi}"),
                                    "group": g_header,
                                    "label": p_label,
                                    "type": "float",
                                    "value": (a.get_f32(p, "Value")? * 1000.0).round() / 1000.0,
                                    "min": a.get_f32(p, "MinValue")?,
                                    "max": a.get_f32(p, "MaxValue")?,
                                }));
                            }
                        }
                    }
                }
                item["parameters"] = json!(sub_params);
            }
            list.push(item);
        }

        clear_hair_guides(a, &m);
        Ok(json!({
            "model_token": m.token,
            "category": normalize_hair_cat(category)?,
            "count": list.len(),
            "nodes": list,
        }))
    })
}

pub fn edit_hair(params: &Value) -> Result<Value> {
    let category = params
        .get("category")
        .and_then(|v| v.as_str())
        .unwrap_or("HairFront");
    let action = params
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("set_params");
    let expected = check_expected_token(params).map(|s| s.to_string());

    let res = crate::run_on_main_thread(|a| {
        let m = resolve_live_model(a, expected.as_deref())?;
        ensure_edit_screen(a, &m)?;
        let design = ensure_hair_design_editor(a, &m, category)?;

        match action {
            "add_procedural" => {
                a.invoke(design, "AddProceduralGuide", &[])?;
                a.invoke(design, "UpdateLists", &[])?;
                let nodes = collect_hair_nodes(a, design)?;
                let added_id = nodes.last().map(|x| x.1.clone());
                clear_hair_guides(a, &m);
                Ok(json!({
                    "ok": true,
                    "action": "add_procedural",
                    "category": normalize_hair_cat(category)?,
                    "added_node_id": added_id,
                    "model_token": m.token,
                }))
            }
            "remove" => {
                let node_id = params
                    .get("node_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow!("'node_id' required for remove"))?;
                let nodes = collect_hair_nodes(a, design)?;
                let (node_obj, _, _) = nodes
                    .into_iter()
                    .find(|(_, id, _)| id == node_id)
                    .ok_or_else(|| anyhow!("UNKNOWN_HAIR_NODE: '{node_id}'"))?;
                a.invoke(design, "set_SelectedItem", &[node_obj as *mut c_void])?;
                a.invoke(design, "DeleteSelectedItem", &[])?;
                clear_hair_guides(a, &m);
                Ok(json!({
                    "ok": true,
                    "action": "remove",
                    "removed_node_id": node_id,
                    "model_token": m.token,
                }))
            }
            "create_material" | "create-material" | "duplicate_material" | "duplicate-material" => {
                let want_dup = action.starts_with("duplicate");
                let node_id_opt = params.get("node_id").and_then(|v| v.as_str());
                let nodes = collect_hair_nodes(a, design)?;
                let targets: Vec<(*mut Il2CppObject, String)> = if let Some(nid) = node_id_opt {
                    let found = nodes
                        .into_iter()
                        .find(|(_, id, _)| id == nid)
                        .ok_or_else(|| anyhow!("UNKNOWN_HAIR_NODE: '{nid}'"))?;
                    vec![(found.0, found.1)]
                } else {
                    nodes
                        .into_iter()
                        .filter(|(_, _, parent)| parent.is_none())
                        .map(|(n, id, _)| (n, id))
                        .collect()
                };
                if targets.is_empty() {
                    bail!("NO_HAIR_GROUPS in category '{}'", normalize_hair_cat(category)?);
                }

                let mut updated = Vec::new();
                for (n_obj, n_id) in targets {
                    let Some(mp_vm) = find_material_param_vm(a, design, n_obj) else {
                        continue;
                    };
                    let before_mat = selected_shared_hair_material_id(a, mp_vm);
                    if a.has_method(mp_vm, "set_IsOverriding", 1) {
                        let _ = a.set_bool(mp_vm, "IsOverriding", true);
                    }
                    if want_dup && before_mat.is_some() {
                        a.invoke(mp_vm, "DuplicateSharedHairMaterial", &[])?;
                    } else {
                        a.invoke(mp_vm, "CreateNewSharedHairMaterial", &[])?;
                    }
                    let after_mat = selected_shared_hair_material_id(a, mp_vm);
                    updated.push(json!({
                        "node_id": n_id,
                        "before_material_id": before_mat,
                        "after_material_id": after_mat,
                    }));
                }
                clear_hair_guides(a, &m);
                Ok(json!({
                    "ok": true,
                    "action": action,
                    "category": normalize_hair_cat(category)?,
                    "updated": updated,
                    "model_token": m.token,
                }))
            }
            "set_params" | "set-params" | "set" => {
                let node_id = params
                    .get("node_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow!("'node_id' required for set_params"))?;
                let nodes = collect_hair_nodes(a, design)?;
                let (node_obj, _, _) = nodes
                    .into_iter()
                    .find(|(_, id, _)| id == node_id)
                    .ok_or_else(|| anyhow!("UNKNOWN_HAIR_NODE: '{node_id}'"))?;

                if let Some(vis) = params.get("visible").and_then(|v| v.as_bool()) {
                    a.set_bool(node_obj, "IsVisible", vis)?;
                }
                if let Some(nm) = params.get("name").and_then(|v| v.as_str()) {
                    let s = a.new_string(nm);
                    a.invoke(
                        node_obj,
                        "set_TranslatedDisplayName",
                        &[s as *mut c_void],
                    )?;
                }
                if let Some(c_val) = params.get("color") {
                    let rgba =
                        vrm_protocol::parse_rgba_color(c_val).map_err(|e| anyhow!(e))?;
                    if a.get_bool(node_obj, "IsGroupColorShown").unwrap_or(false) {
                        let mut c = ColorRgba {
                            r: rgba[0],
                            g: rgba[1],
                            b: rgba[2],
                            a: rgba[3],
                        };
                        a.invoke(
                            node_obj,
                            "set_GroupColor",
                            &[&mut c as *mut ColorRgba as *mut c_void],
                        )?;
                    }
                }
                if a.has_method(node_obj, "get_HairGroupPath", 0)
                    && (params.get("position").is_some()
                        || params.get("scale").is_some()
                        || params.get("rotation").is_some())
                {
                    let hg_path = a.get_obj(node_obj, "HairGroupPath")?;
                    let active_model = a.get_obj(m.context, "ActiveModel")?;
                    let q_cls = a.find_class(
                        "VRoidCore",
                        "VRoidCore.Editing.Query.GetGuideOriginTransformQuery",
                    )?;
                    let q = a.alloc_object(q_cls)?;
                    a.invoke(q, ".ctor", &[hg_path as *mut c_void])?;
                    let boxed_trs = a.invoke(q, "Execute", &[active_model as *mut c_void])?;
                    if let Some(pos_arr) = params.get("position").and_then(|v| v.as_array()) {
                        if pos_arr.len() == 3 {
                            let v = Vec3 {
                                x: pos_arr[0].as_f64().unwrap_or(0.0) as f32,
                                y: pos_arr[1].as_f64().unwrap_or(0.0) as f32,
                                z: pos_arr[2].as_f64().unwrap_or(0.0) as f32,
                            };
                            a.set_field_val(boxed_trs, "Position", &v)?;
                        }
                    }
                    if let Some(sc_arr) = params.get("scale").and_then(|v| v.as_array()) {
                        if sc_arr.len() == 3 {
                            let v = Vec3 {
                                x: (sc_arr[0].as_f64().unwrap_or(1.0) as f32).max(0.05),
                                y: (sc_arr[1].as_f64().unwrap_or(1.0) as f32).max(0.05),
                                z: (sc_arr[2].as_f64().unwrap_or(1.0) as f32).max(0.05),
                            };
                            a.set_field_val(boxed_trs, "Scale", &v)?;
                        }
                    }
                    if let Some(rot_arr) = params.get("rotation").and_then(|v| v.as_array()) {
                        if rot_arr.len() == 4 {
                            let qv = Quat {
                                x: rot_arr[0].as_f64().unwrap_or(0.0) as f32,
                                y: rot_arr[1].as_f64().unwrap_or(0.0) as f32,
                                z: rot_arr[2].as_f64().unwrap_or(0.0) as f32,
                                w: rot_arr[3].as_f64().unwrap_or(1.0) as f32,
                            };
                            a.set_field_val(boxed_trs, "Rotation", &qv)?;
                        }
                    }
                    let cmd_cls = a.find_class(
                        "VRoidCore",
                        "VRoidCore.Editing.History.Command.SetGuideOriginTransformCommand",
                    )?;
                    let cmd = a.alloc_object(cmd_cls)?;
                    let unboxed_trs = unsafe { (a.object_unbox)(boxed_trs) };
                    a.invoke(cmd, ".ctor", &[hg_path as *mut c_void, unboxed_trs])?;
                    a.invoke(m.context, "ExecuteSyncCommand", &[cmd as *mut c_void])?;
                }
                if let Some(changes) = params.get("changes").and_then(|v| v.as_object()) {
                    let mode = a.get_obj(design, "Mode")?;
                    let prop = a.invoke(mode, "CreateProperty", &[node_obj as *mut c_void])?;
                    let groups = a.enumerate(a.get_obj(prop, "Groups")?)?;
                    for (k, val_j) in changes {
                        let mut found = false;
                        for (gi, g) in groups.iter().enumerate() {
                            for (pi, p) in a
                                .enumerate(a.get_obj(*g, "ParameterItems")?)?
                                .into_iter()
                                .enumerate()
                            {
                                let key_id = format!("{gi}/{pi}");
                                let p_label = a.display_label(p, "");
                                if k == &key_id || p_label.eq_ignore_ascii_case(k) {
                                    if a.has_method(p, "set_Value", 1) {
                                        let val_m = a.find_method(
                                            unsafe { (a.object_get_class)(p) },
                                            "get_Value",
                                            0,
                                        )?;
                                        let ret_ty = a.type_name_of(unsafe {
                                            (a.method_get_return_type)(val_m)
                                        });
                                        if ret_ty == "System.Int32" {
                                            let iv = val_j
                                                .as_i64()
                                                .ok_or_else(|| anyhow!("Expected integer for {k}"))?
                                                as i32;
                                            a.set_i32(p, "Value", iv)?;
                                        } else {
                                            let fv = val_j
                                                .as_f64()
                                                .ok_or_else(|| anyhow!("Expected float for {k}"))?
                                                as f32;
                                            a.set_f32(p, "Value", fv)?;
                                        }
                                        found = true;
                                        break;
                                    }
                                }
                            }
                            if found {
                                break;
                            }
                        }
                        if !found {
                            bail!("UNKNOWN_HAIR_PARAM: '{k}'");
                        }
                    }
                }
                clear_hair_guides(a, &m);
                Ok(json!({
                    "ok": true,
                    "action": "set_params",
                    "node_id": node_id,
                    "model_token": m.token,
                }))
            }
            other => bail!("UNKNOWN_HAIR_ACTION '{other}' (expected add_procedural, remove, or set_params)"),
        }
    })?;

    wait_until_settled(2, Duration::from_secs(20))?;
    Ok(res)
}

pub fn list_hair_bones(params: &Value) -> Result<Value> {
    let category = params
        .get("category")
        .and_then(|v| v.as_str())
        .unwrap_or("HairFront");
    crate::run_on_main_thread(|a| {
        let m = resolve_live_model(a, None)?;
        let bone_ed = ensure_hair_bone_editor(a, &m, category)?;
        let mut groups = Vec::new();
        for n in a.enumerate(a.get_obj(bone_ed, "GroupedBoneGroups")?)? {
            let p = a.get_field_ptr(n, "boneGroupPath")?;
            let tid = a.get_string(p, "TransferableId")?.unwrap_or_default();
            let bid = a.get_string(p, "BoneGroupId")?.unwrap_or_default();
            groups.push(json!({
                "id": format!("{tid}/{bid}"),
                "name": a.display_label(n, &bid),
            }));
        }
        clear_hair_guides(a, &m);
        Ok(json!({
            "model_token": m.token,
            "category": normalize_hair_cat(category)?,
            "count": groups.len(),
            "groups": groups,
        }))
    })
}

pub fn generate_hair_bones(params: &Value) -> Result<Value> {
    let category = params
        .get("category")
        .and_then(|v| v.as_str())
        .unwrap_or("HairFront");
    let count = params.get("count").and_then(|v| v.as_i64()).map(|n| n as i32);
    let edge = params.get("edge").and_then(|v| v.as_f64()).map(|n| n as f32);
    let expected = check_expected_token(params).map(|s| s.to_string());

    let res = crate::run_on_main_thread(|a| {
        let m = resolve_live_model(a, expected.as_deref())?;
        ensure_edit_screen(a, &m)?;
        let bone_ed = ensure_hair_bone_editor(a, &m, category)?;
        let gen = a.get_obj(bone_ed, "BoneGroupGeneration")?;
        if let Some(c) = count {
            a.set_i32(gen, "Count", c.clamp(1, 100))?;
        }
        if let Some(e) = edge {
            a.set_f32(gen, "Edge", e.clamp(0.0, 1.0))?;
        }
        a.invoke(bone_ed, "GenHairBoneGroup", &[])?;
        clear_hair_guides(a, &m);
        Ok(json!({
            "ok": true,
            "category": normalize_hair_cat(category)?,
            "model_token": m.token,
        }))
    })?;
    wait_until_settled(2, Duration::from_secs(15))?;
    Ok(res)
}

fn ensure_accessory_editor(a: &Il2CppApi, m: &LiveModel) -> Result<*mut Il2CppObject> {
    let acc = a.get_obj(m.edit_root, "AccessoryEditor")?;
    if !a.get_bool(acc, "IsFeatureActive").unwrap_or(false) {
        a.invoke(acc, "OnEnterFeature", &[])?;
    }
    Ok(acc)
}

pub fn list_accessories(params: &Value) -> Result<Value> {
    let include_templates = params
        .get("include_templates")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let expected = check_expected_token(params).map(|s| s.to_string());

    crate::run_on_main_thread(|a| {
        let m = resolve_live_model(a, expected.as_deref())?;
        let acc = ensure_accessory_editor(a, &m)?;
        let shape_cats = a.enumerate(a.get_obj(acc, "ShapeParameterCategories")?)?;

        let mut templates = Vec::new();
        let mut instances = Vec::new();
        let mut seen_inst = std::collections::HashSet::new();

        for cat in shape_cats {
            a.invoke(
                acc,
                "set_SelectedShapeParameterCategory",
                &[cat as *mut c_void],
            )?;
            let gtype = a.get_string(cat, "TransferableGroupType")?.unwrap_or_default();
            let slot = gtype.rsplit('.').next().unwrap_or(&gtype).to_string();

            if include_templates {
                for t in a.enumerate(a.get_obj(acc, "Templates")?)? {
                    let tgt = a.get_field_ptr(t, "transferableGroupTemplate")?;
                    let tid = a
                        .get_field_ptr(tgt, "id")
                        .ok()
                        .and_then(|s| a.read_string(s))
                        .unwrap_or_default();
                    templates.push(json!({
                        "template_id": tid,
                        "slot": slot,
                        "label": a.display_label(t, &tid),
                    }));
                }
            }

            for inst in a.enumerate(a.get_obj(acc, "Instances")?)? {
                let info = a.get_field_ptr(inst, "transferableInfo")?;
                let iid = a.get_string(info, "Id")?.unwrap_or_default();
                if !seen_inst.insert(iid.clone()) {
                    continue;
                }
                let visible = a.get_bool(inst, "IsVisible").unwrap_or(true);
                let mut shape_params = Vec::new();
                for (si, sp) in a.enumerate(a.get_obj(inst, "Parameters")?)?.into_iter().enumerate() {
                    let getter = if a.has_method(sp, "get_CombinedValue", 0) {
                        "CombinedValue"
                    } else {
                        "ModelValue"
                    };
                    shape_params.push(json!({
                        "index": si,
                        "label": a.display_label(sp, &format!("shape_{si}")),
                        "value": (a.get_f32(sp, getter).unwrap_or(0.0) * 1000.0).round() / 1000.0,
                        "min": a.get_f32(sp, "MinValue").unwrap_or(0.0),
                        "max": a.get_f32(sp, "MaxValue").unwrap_or(1.0),
                    }));
                }
                instances.push(json!({
                    "instance_id": iid,
                    "slot": slot,
                    "label": a.display_label(inst, &iid),
                    "visible": visible,
                    "shape_parameters": shape_params,
                }));
            }
        }

        let mut out = json!({
            "model_token": m.token,
            "instance_count": instances.len(),
            "instances": instances,
        });
        if include_templates {
            out["templates"] = json!(templates);
        }
        Ok(out)
    })
}

pub fn edit_accessory(params: &Value) -> Result<Value> {
    let action = params
        .get("action")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("Missing 'action' (add, remove, duplicate, configure)"))?;
    let expected = check_expected_token(params).map(|s| s.to_string());

    let res = crate::run_on_main_thread(|a| {
        let m = resolve_live_model(a, expected.as_deref())?;
        ensure_edit_screen(a, &m)?;
        let acc = ensure_accessory_editor(a, &m)?;
        let shape_cats = a.enumerate(a.get_obj(acc, "ShapeParameterCategories")?)?;

        match action {
            "add" => {
                let template_id = params
                    .get("template_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow!("'template_id' required for add"))?;
                for cat in shape_cats {
                    a.invoke(
                        acc,
                        "set_SelectedShapeParameterCategory",
                        &[cat as *mut c_void],
                    )?;
                    for t in a.enumerate(a.get_obj(acc, "Templates")?)? {
                        let tgt = a.get_field_ptr(t, "transferableGroupTemplate")?;
                        let tid = a
                            .get_field_ptr(tgt, "id")
                            .ok()
                            .and_then(|s| a.read_string(s))
                            .unwrap_or_default();
                        if tid.eq_ignore_ascii_case(template_id)
                            || a.display_label(t, "").eq_ignore_ascii_case(template_id)
                        {
                            a.invoke(acc, "set_SelectedTemplate", &[t as *mut c_void])?;
                            return Ok(json!({
                                "ok": true,
                                "action": "add",
                                "template_id": tid,
                                "model_token": m.token,
                            }));
                        }
                    }
                }
                bail!("UNKNOWN_ACCESSORY_TEMPLATE: '{template_id}'");
            }
            "remove" | "duplicate" | "configure" => {
                let instance_id = params
                    .get("instance_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow!("'instance_id' required for {action}"))?;
                let mut target_inst: *mut Il2CppObject = ptr::null_mut();
                for cat in shape_cats {
                    a.invoke(
                        acc,
                        "set_SelectedShapeParameterCategory",
                        &[cat as *mut c_void],
                    )?;
                    for inst in a.enumerate(a.get_obj(acc, "Instances")?)? {
                        let info = a.get_field_ptr(inst, "transferableInfo")?;
                        let iid = a.get_string(info, "Id")?.unwrap_or_default();
                        if iid == instance_id {
                            target_inst = inst;
                            break;
                        }
                    }
                    if !target_inst.is_null() {
                        break;
                    }
                }
                if target_inst.is_null() {
                    bail!("UNKNOWN_ACCESSORY_INSTANCE: '{instance_id}'");
                }
                a.invoke(acc, "set_SelectedInstance", &[target_inst as *mut c_void])?;

                if action == "remove" {
                    a.invoke(acc, "RemoveSelectedInstance", &[])?;
                    return Ok(json!({ "ok": true, "action": "remove", "instance_id": instance_id, "model_token": m.token }));
                }
                if action == "duplicate" {
                    a.invoke(acc, "DuplicateSelectedInstance", &[])?;
                    return Ok(json!({ "ok": true, "action": "duplicate", "instance_id": instance_id, "model_token": m.token }));
                }

                // configure: visible, bone_index, position, scale, rotation, shape
                if let Some(vis) = params.get("visible").and_then(|v| v.as_bool()) {
                    let cmd_cls = a.find_class(
                        "VRoidCore",
                        "VRoidCore.Editing.History.Command.SetTransferableVisibilityCommand",
                    )?;
                    let cmd = a.alloc_object(cmd_cls)?;
                    let s_id = a.new_string(instance_id);
                    let mut vb: u8 = if vis { 1 } else { 0 };
                    a.invoke(
                        cmd,
                        ".ctor",
                        &[s_id as *mut c_void, &mut vb as *mut u8 as *mut c_void],
                    )?;
                    a.invoke(m.context, "ExecuteSyncCommand", &[cmd as *mut c_void])?;
                }
                if let Some(bi) = params.get("bone_index").and_then(|v| v.as_i64()) {
                    a.set_i32(target_inst, "SelectedBoneIndex", bi as i32)?;
                }
                if params.get("position").is_some()
                    || params.get("scale").is_some()
                    || params.get("rotation").is_some()
                {
                    let active_model = a.get_obj(m.context, "ActiveModel")?;
                    let q_cls = a.find_class("VRoidCore", "VRoidCore.Editing.Query.GetPartOriginQuery")?;
                    let q = a.alloc_object(q_cls)?;
                    let s_id = a.new_string(instance_id);
                    a.invoke(q, ".ctor", &[s_id as *mut c_void])?;
                    let origin = a.invoke(q, "Execute", &[active_model as *mut c_void])?;
                    let boxed_trs = a.invoke(origin, "get_Transform", &[])?;
                    if let Some(pos_arr) = params.get("position").and_then(|v| v.as_array()) {
                        if pos_arr.len() == 3 {
                            let v = Vec3 {
                                x: pos_arr[0].as_f64().unwrap_or(0.0) as f32,
                                y: pos_arr[1].as_f64().unwrap_or(0.0) as f32,
                                z: pos_arr[2].as_f64().unwrap_or(0.0) as f32,
                            };
                            a.set_field_val(boxed_trs, "Position", &v)?;
                        }
                    }
                    if let Some(sc_arr) = params.get("scale").and_then(|v| v.as_array()) {
                        if sc_arr.len() == 3 {
                            let v = Vec3 {
                                x: (sc_arr[0].as_f64().unwrap_or(1.0) as f32).max(0.01),
                                y: (sc_arr[1].as_f64().unwrap_or(1.0) as f32).max(0.01),
                                z: (sc_arr[2].as_f64().unwrap_or(1.0) as f32).max(0.01),
                            };
                            a.set_field_val(boxed_trs, "Scale", &v)?;
                        }
                    }
                    if let Some(rot_arr) = params.get("rotation").and_then(|v| v.as_array()) {
                        if rot_arr.len() == 4 {
                            let qv = Quat {
                                x: rot_arr[0].as_f64().unwrap_or(0.0) as f32,
                                y: rot_arr[1].as_f64().unwrap_or(0.0) as f32,
                                z: rot_arr[2].as_f64().unwrap_or(0.0) as f32,
                                w: rot_arr[3].as_f64().unwrap_or(1.0) as f32,
                            };
                            a.set_field_val(boxed_trs, "Rotation", &qv)?;
                        }
                    }
                    let cmd_cls = a.find_class(
                        "VRoidCore",
                        "VRoidCore.Editing.History.Command.SetPartOriginTransformCommand",
                    )?;
                    let cmd = a.alloc_object(cmd_cls)?;
                    let unboxed_trs = unsafe { (a.object_unbox)(boxed_trs) };
                    a.invoke(cmd, ".ctor", &[s_id as *mut c_void, unboxed_trs])?;
                    a.invoke(m.context, "ExecuteSyncCommand", &[cmd as *mut c_void])?;
                }
                if let Some(shape_obj) = params.get("shape").and_then(|v| v.as_object()) {
                    let sps = a.enumerate(a.get_obj(target_inst, "Parameters")?)?;
                    for (k, val_j) in shape_obj {
                        let fv = val_j
                            .as_f64()
                            .ok_or_else(|| anyhow!("Expected float for accessory shape '{k}'"))?
                            as f32;
                        let target_sp = if let Ok(idx) = k.parse::<usize>() {
                            sps.get(idx).copied()
                        } else {
                            sps.iter()
                                .copied()
                                .find(|&sp| a.display_label(sp, "").eq_ignore_ascii_case(k))
                        }
                        .ok_or_else(|| anyhow!("UNKNOWN_ACCESSORY_SHAPE_PARAM: '{k}'"))?;
                        let setter = if a.has_method(target_sp, "set_CombinedValue", 1) {
                            "set_CombinedValue"
                        } else {
                            "set_ModelValue"
                        };
                        a.set_f32(target_sp, setter, fv)?;
                    }
                }

                Ok(json!({
                    "ok": true,
                    "action": "configure",
                    "instance_id": instance_id,
                    "model_token": m.token,
                }))
            }
            other => bail!("UNKNOWN_ACCESSORY_ACTION: '{other}'"),
        }
    })?;

    wait_until_settled(3, Duration::from_secs(20))?;
    Ok(res)
}
